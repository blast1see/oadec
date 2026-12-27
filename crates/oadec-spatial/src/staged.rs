//! A file written beside its name and moved onto it once it is whole.
//!
//! An output that fails, or a run that is killed, must leave the file that
//! was at its name as it was. So nothing is written at the name: a
//! [`Staged`] is a new file in the folder of the output, under a name of its
//! own, and [`publish_all`] moves it, or the files of a set together, onto
//! the names asked for once every byte is on the disk. What did not get to
//! its end can be kept beside the name instead ([`Staged::keep_partial`]),
//! and a [`Staged`] that is dropped removes the file it made and no other.
//!
//! A link is followed: the file it leads to is replaced and the link stays.
//! A device, a pipe and a named data stream of a Windows file have no name
//! another file can be moved onto; they are written as they are opened.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Why an output is not the whole of what was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// The input ends inside its last frame or access unit.
    Input,
    /// The output ends where the channels or the sampling frequency of the
    /// stream changed.
    Layout,
    /// The decode could not go on.
    Decode,
    /// The output is whole and could not be moved onto its name.
    Held,
}

impl Cut {
    /// The reason in words, for a line that names the file.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Input => "the input ends inside its last unit",
            Self::Layout => {
                "it ends where the channels or the sampling frequency of the stream changed"
            }
            Self::Decode => "the decode could not go on",
            Self::Held => "it is whole and could not be moved onto its name",
        }
    }
}

/// Where a file of an output ended up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivered {
    /// The name asked for.
    pub asked: PathBuf,
    /// The name the file has.
    pub path: PathBuf,
    /// Why the file is not at the name asked for; `None` where it is.
    pub partial: Option<Cut>,
}

impl Delivered {
    /// What a run says of a file that is not at the name asked for.
    #[must_use]
    pub fn said(&self) -> Option<String> {
        self.partial.map(|why| {
            format!(
                "warning: the output is partial ({}): {}",
                why.words(),
                self.path.display()
            )
        })
    }
}

/// The name partial output of a file named `name` is kept under: `.partial`
/// before the extension, or after a name that has none or whose end is no
/// extension (`at_the_end`: the label of a mono file, the number of a part).
#[must_use]
pub fn partial_name(name: &Path, at_the_end: bool) -> PathBuf {
    numbered_partial(name, at_the_end, 1)
}

/// Every name partial output of a file named `name` can be kept under
/// ([`Staged::keep_partial`]), whatever its end is.
pub fn partial_names(name: &Path) -> impl Iterator<Item = PathBuf> {
    let numbered = |k| [false, true].map(|at_the_end| numbered_partial(name, at_the_end, k));
    PARTIALS.into_iter().flat_map(numbered)
}

/// The name of the file whose partial output is kept under `name`, where
/// `name` is one of [`partial_names`]: `film.wav` of `film.partial-2.wav`.
#[must_use]
pub fn whole_name(name: &Path) -> Option<PathBuf> {
    let file = name.file_name()?.to_str()?;
    let marks = |part: &str| {
        // Windows does not tell the case of a name
        let part = if cfg!(windows) {
            part.to_ascii_lowercase()
        } else {
            part.to_string()
        };
        PARTIALS
            .into_iter()
            .any(|k| format!(".{part}") == partial_mark(k))
    };
    let (rest, last) = file.rsplit_once('.')?;
    let whole = if marks(last) {
        rest.to_string()
    } else {
        let (stem, mark) = rest.rsplit_once('.')?;
        marks(mark).then(|| format!("{stem}.{last}"))?
    };
    (!whole.is_empty()).then(|| name.with_file_name(whole))
}

/// The numbers of the partial names of a file.
const PARTIALS: [usize; 9] = [1, 2, 3, 4, 5, 6, 7, 8, 9];

fn partial_mark(k: usize) -> String {
    if k == 1 {
        ".partial".to_string()
    } else {
        format!(".partial-{k}")
    }
}

fn numbered_partial(name: &Path, at_the_end: bool, k: usize) -> PathBuf {
    let mark = partial_mark(k);
    match (name.file_stem(), name.extension()) {
        (Some(stem), Some(ext)) if !at_the_end => {
            let mut file = stem.to_os_string();
            file.push(mark);
            file.push(".");
            file.push(ext);
            name.with_file_name(file)
        }
        _ => {
            let mut file = name.as_os_str().to_os_string();
            file.push(mark);
            PathBuf::from(file)
        }
    }
}

/// A file being written beside the name it is for.
#[derive(Debug)]
pub struct Staged {
    asked: PathBuf,
    /// The file `asked` leads to.
    target: PathBuf,
    /// The file made, until it is moved or removed; `None` for what is
    /// written as it is opened.
    temp: Option<PathBuf>,
    /// A second handle of the file made, to put its bytes on the disk with
    /// once its writer has closed it.
    file: Option<File>,
}

impl Staged {
    /// Makes the file to write for the output `path`.
    ///
    /// # Errors
    /// Where a file cannot be made in the folder of the output, and where
    /// the file at `path` is closed to writing: that is refused here, before
    /// any work, although only its name would change. One that another
    /// program holds is not: it may be let go of before the move.
    pub fn create(path: &Path) -> io::Result<(Self, File)> {
        Self::create_checked(path, |_, _| Ok(()))
    }

    /// [`Staged::create`], where `accepts` is asked of the file that is at
    /// the name, if one is, before anything is made or emptied.
    ///
    /// # Errors
    /// Those of [`Staged::create`], and that of `accepts`.
    pub fn create_checked(
        path: &Path,
        accepts: impl FnOnce(&Path, &Metadata) -> io::Result<()>,
    ) -> io::Result<(Self, File)> {
        let Some(target) = place(path)? else {
            if let Ok(there) = path.metadata()
                && there.is_file()
            {
                accepts(path, &there)?;
            }
            let file = File::create(path)?;
            let staged = Self {
                asked: path.to_path_buf(),
                target: path.to_path_buf(),
                temp: None,
                file: None,
            };
            return Ok((staged, file));
        };
        let old = match open_to_write(&target) {
            Ok(old) => Some(old),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(old) = &old {
            accepts(&target, old)?;
        }
        let (temp, file) = beside(&target, old.as_ref())?;
        let mut staged = Self {
            asked: path.to_path_buf(),
            target,
            temp: Some(temp),
            file: None,
        };
        #[cfg(feature = "fails-to-write")]
        let file = if staged.asked.file_name().is_some_and(|n| {
            let n = n.to_string_lossy();
            n.contains("fails-to-write") && (!n.contains("p1-only") || n.contains(".p1."))
        }) {
            drop(file);
            File::open(staged.temp.as_deref().expect("made above"))?
        } else {
            file
        };
        staged.file = Some(file.try_clone()?);
        Ok((staged, file))
    }

    /// The name asked for.
    #[must_use]
    pub fn asked(&self) -> &Path {
        &self.asked
    }

    /// Whether the output is a device, a pipe or a data stream, which is
    /// written as it is opened and has nothing to move.
    #[must_use]
    pub const fn is_direct(&self) -> bool {
        self.temp.is_none()
    }

    /// Puts the bytes of the file on the disk, once its writer has closed
    /// it. A file system that cannot be asked to is taken at its word.
    ///
    /// # Errors
    /// What the system says: the file is then not known to be whole.
    pub fn sync(&mut self) -> io::Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        match file.sync_all() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) =>
            {
                Ok(())
            }
            r => r,
        }
    }

    /// Keeps the file beside the name asked for, as [`partial_name`] names
    /// it. A partial file of an earlier run there is replaced; a name that
    /// is taken by anything but a file, that `refuses` (the input of the
    /// run), that is closed to writing or that cannot be moved onto is passed
    /// over for the next number. `Err` is the name the file was made under,
    /// where no name could be had: it is left there, and the caller says so.
    pub fn keep_partial(
        mut self,
        at_the_end: bool,
        refuses: impl Fn(&Path) -> bool,
    ) -> Result<PathBuf, PathBuf> {
        let _ = self.sync();
        let Some(temp) = self.temp.take() else {
            return Ok(self.asked.clone());
        };
        for k in PARTIALS {
            let name = numbered_partial(&self.target, at_the_end, k);
            let free = match name.symlink_metadata() {
                Ok(m) => {
                    let closed = |e: io::Error| e.kind() == io::ErrorKind::PermissionDenied;
                    // the input is not opened to write, not even to look
                    m.is_file()
                        && !m.permissions().readonly()
                        && !refuses(&name)
                        && !open_to_write(&name).is_err_and(closed)
                }
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            };
            if free && std::fs::rename(&temp, &name).is_ok() {
                sync_folder(&name);
                return Ok(name);
            }
        }
        Err(temp)
    }

    /// Removes the file made, and no other: what is written as it is opened
    /// stays. A line says so where it cannot be removed, as
    /// [`crate::remove_taken_back`] gives it.
    #[must_use]
    pub fn discard(mut self) -> Option<String> {
        self.file = None;
        crate::remove_taken_back(&self.temp.take()?)
    }

    /// Moves the file onto its name. With `keep_old`, the file that was
    /// there is kept under the name handed back, until the set is whole;
    /// `lines` is told of one that stays under it.
    fn move_on(&self, keep_old: bool, lines: &mut Vec<String>) -> io::Result<Option<PathBuf>> {
        let Some(temp) = &self.temp else {
            return Ok(None);
        };
        let there = match self.target.symlink_metadata() {
            Ok(m) if m.is_file() => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            // put there since the file was made: it is not this run's to move
            Ok(_) => return Err(io::Error::other("the name is taken by no regular file")),
            Err(e) => return Err(e),
        };
        if !keep_old || !there {
            return rename_patiently(temp, &self.target).map(|()| None);
        }
        let (old, linked) = keep_aside(&self.target, lines)?;
        rename_patiently(temp, &self.target).inspect_err(|_| {
            lines.extend(if linked {
                self.drop_old(&old)
            } else {
                self.put_back(&old)
            });
        })?;
        Ok(Some(old))
    }

    /// Takes back what [`Staged::move_on`] did. The line of a name that does
    /// not have what it had says what it has, and where the old file is. A
    /// new file that cannot be moved away is where it was asked for, and no
    /// longer one this run made beside it.
    fn move_back(&mut self, old: Option<PathBuf>) -> Option<String> {
        let temp = self.temp.take()?;
        if let Err(e) = rename_patiently(&self.target, &temp) {
            let old = old.map_or(String::new(), |old| {
                format!(", and the file that was there is {}", old.display())
            });
            return Some(format!(
                "warning: {} has the new file, which could not be taken back{old}: {e}",
                self.asked.display()
            ));
        }
        self.temp = Some(temp);
        self.put_back(&old?)
    }

    /// Gives the file kept as `old` its name again, or says where it is.
    fn put_back(&self, old: &Path) -> Option<String> {
        rename_patiently(old, &self.target).err().map(|e| {
            format!(
                "warning: the file that was at {} could not be put back and is {}: {e}",
                self.asked.display(),
                old.display()
            )
        })
    }

    /// Removes the name `old` of a file that is not needed under it.
    fn drop_old(&self, old: &Path) -> Option<String> {
        std::fs::remove_file(old).err().map(|e| {
            format!(
                "warning: the file that was at {} could not be removed from {}: {e}",
                self.asked.display(),
                old.display()
            )
        })
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        self.file = None;
        if let Some(temp) = self.temp.take() {
            let _ = std::fs::remove_file(temp);
        }
    }
}

/// A set that could not be moved onto its names. Every name has what it had
/// before, but for those `lines` tells of, and the files are handed back to be
/// kept or dropped.
#[derive(Debug)]
pub struct NotPublished {
    /// The name asked for that could not be had.
    pub asked: PathBuf,
    /// Why.
    pub error: io::Error,
    /// The files of the set, in their order.
    pub files: Vec<Staged>,
    /// A line for each name that could not be given back what it had, and
    /// for each old file left under another.
    pub lines: Vec<String>,
}

/// Moves the files of a set onto their names, in their order, once the
/// bytes of all of them are on the disk. Where one cannot be moved, those
/// moved before it are taken back: the names hold the old set or the new
/// one. A run killed between two moves can leave some of each; the old files
/// are then still beside them, as `<name>.oadec-old-<process>-<n>`. Gives a
/// line for each old file that could not be removed from there.
///
/// # Errors
/// [`NotPublished`], with the files.
pub fn publish_all(mut files: Vec<Staged>) -> Result<Vec<String>, Box<NotPublished>> {
    let mut failed = None;
    for (k, file) in files.iter_mut().enumerate() {
        if let Err(e) = file.sync() {
            failed = Some((k, e));
            break;
        }
    }
    let set = files.len() > 1;
    let mut old: Vec<Option<PathBuf>> = Vec::with_capacity(files.len());
    let mut lines = Vec::new();
    if failed.is_none() {
        for (k, file) in files.iter().enumerate() {
            match file.move_on(set, &mut lines) {
                Ok(kept) => old.push(kept),
                Err(e) => {
                    failed = Some((k, e));
                    break;
                }
            }
        }
    }
    if failed.is_some() {
        for (file, kept) in files.iter_mut().zip(old.drain(..)).rev() {
            lines.extend(file.move_back(kept));
        }
    }
    if let Some((k, error)) = failed {
        return Err(Box::new(NotPublished {
            asked: files[k].asked.clone(),
            error,
            files,
            lines,
        }));
    }
    for (file, old) in files.iter_mut().zip(old) {
        lines.extend(old.and_then(|old| file.drop_old(&old)));
        if file.temp.take().is_some() {
            sync_folder(&file.target);
        }
    }
    Ok(lines)
}

/// What the file at `path`, which stays as it is, says of itself, where it
/// is open to writing. One that another program holds counts as open.
///
/// # Errors
/// The system's refusal to open it to write.
pub fn open_to_write(path: &Path) -> io::Result<Metadata> {
    step("open", path, path)?;
    match OpenOptions::new().write(true).open(path) {
        Ok(file) => file.metadata(),
        // a sharing or a lock violation; a file that is read-only is refused
        // as such before it is looked at who holds it
        Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) => path.metadata(),
        Err(e) => Err(e),
    }
}

/// The file the output `path` leads to, or `None` for what no other file
/// can be moved onto.
fn place(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut at = without_unnamed_stream(path);
    for _ in 0..40 {
        if has_no_file_name(&at) {
            return Ok(None);
        }
        if names_a_folder(&at) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "this is the name of a folder and not of a file",
            ));
        }
        match at.symlink_metadata() {
            Ok(m) if m.is_symlink() => {}
            Ok(m) if m.is_file() || m.is_dir() => return Ok(Some(at)),
            Ok(_) => return Ok(None),
            // `NUL` and others refuse the question
            Err(_) if dos_device(&at) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(at)),
            Err(e) => return Err(e),
        }
        let to = std::fs::read_link(&at)?;
        at = at.parent().unwrap_or(Path::new("")).join(to);
    }
    Err(io::Error::other("too many symbolic links"))
}

/// Whether `path` ends as only the name of a folder does. [`Path`] takes
/// `gone/` and `gone/.` for a file `gone`.
fn names_a_folder(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    let last = bytes.rsplit(|&b| std::path::is_separator(b.into())).next();
    matches!(last, None | Some(b"" | b"." | b".."))
}

/// `path` without the `::$DATA` that names the unnamed data stream of a
/// Windows file, which is the file.
fn without_unnamed_stream(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(name) = path.file_name() {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        let wide: Vec<u16> = name.encode_wide().collect();
        let end = wide.len().saturating_sub("::$DATA".len());
        if end > 0 && String::from_utf16_lossy(&wide[end..]).eq_ignore_ascii_case("::$DATA") {
            return path.with_file_name(std::ffi::OsString::from_wide(&wide[..end]));
        }
    }
    path.to_path_buf()
}

/// Whether `path` names a device of Windows from any folder, as `NUL` does.
#[must_use]
pub fn dos_device(path: &Path) -> bool {
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if matches!(path.components().next(), Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim())
        {
            return false;
        }
        let name = path.file_name().or_else(|| match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::DeviceNS(name) => Some(name),
                _ => None,
            },
            _ => None,
        });
        name.is_some_and(|name| {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            let stem = upper.split('.').next().unwrap_or_default().trim_end();
            matches!(stem, "NUL" | "CON" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
                || ["COM", "LPT"].iter().any(|&prefix| {
                    stem.strip_prefix(prefix).is_some_and(|n| {
                        matches!(
                            n,
                            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                        )
                    })
                })
        })
    }
}

/// Whether `path` names an open handle, a device or a data stream of a file
/// rather than a file of a folder.
fn has_no_file_name(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if let Some(Component::Prefix(prefix)) = path.components().next() {
            match prefix.kind() {
                Prefix::DeviceNS(_) => return true,
                Prefix::UNC(_, share) if share.eq_ignore_ascii_case("pipe") => return true,
                _ => {}
            }
        }
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().contains(':'))
    }
    #[cfg(not(windows))]
    {
        (path.starts_with("/dev") && !path.starts_with("/dev/shm")) || path.starts_with("/proc")
    }
}

/// The number of the next name.
static NEXT: AtomicU32 = AtomicU32::new(0);

/// A name in the folder of `target` that no other run and no other file of
/// this one is given. A file under it is of no use once its run has ended.
fn spare_name(target: &Path) -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".oadec-{}-{n}.tmp", std::process::id()))
}

/// Gives the file at `target` a name that no file has, and says whether it
/// has its own too: a file system without links has the file moved. Nothing
/// says that a file under such a name may be deleted, since it can be the
/// last copy after a run that was killed. `lines` is told of an empty file
/// that stays under one, which is no old file.
fn keep_aside(target: &Path, lines: &mut Vec<String>) -> io::Result<(PathBuf, bool)> {
    let taken = |e: &io::Error| e.kind() == io::ErrorKind::AlreadyExists;
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // a name near the longest there can be has no room for more
        let name = target.file_name().filter(|name| name.len() < 200);
        let mut old = name.unwrap_or_default().to_os_string();
        old.push(format!(".oadec-old-{}-{n}", std::process::id()));
        let old = target.with_file_name(old);
        match step("link", target, &old).and_then(|()| std::fs::hard_link(target, &old)) {
            Ok(()) => return Ok((old, true)),
            Err(e) if taken(&e) => continue,
            Err(_) => {}
        }
        // a move would replace a file of the name: an empty one of this run
        // holds it
        match OpenOptions::new().write(true).create_new(true).open(&old) {
            Ok(_) => {}
            Err(e) if taken(&e) => continue,
            Err(e) => return Err(e),
        }
        return match rename_patiently(target, &old) {
            Ok(()) => Ok((old, false)),
            Err(e) => {
                let removed = step("remove", &old, &old).and_then(|()| std::fs::remove_file(&old));
                lines.extend(removed.err().map(|e| {
                    format!(
                        "warning: {} is an empty file that could not be removed, and not the file at {}, which stays: {e}",
                        old.display(),
                        target.display()
                    )
                }));
                Err(e)
            }
        };
    }
}

/// A new file in the folder of `target`, which on Unix is open to whom the
/// file it is to replace is open to.
fn beside(target: &Path, old: Option<&Metadata>) -> io::Result<(PathBuf, File)> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(old) = old {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        options.mode(old.permissions().mode() & 0o777);
    }
    loop {
        let temp = spare_name(target);
        match options.open(&temp) {
            // left by a run that was killed and had the same number
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!("{e} (the output is written to a new file beside it first)"),
                ));
            }
            Ok(file) => {
                #[cfg(unix)]
                if let Some(old) = old {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = old.permissions().mode() & 0o777;
                    let _ = file.set_permissions(std::fs::Permissions::from_mode(mode));
                }
                #[cfg(not(unix))]
                let _ = old;
                return Ok((temp, file));
            }
        }
    }
}

/// Moves `from` onto `to`. Windows refuses it while another program has
/// either open without letting it go, as a virus scanner or a player does
/// for a moment: it is tried again for a little over a second.
fn rename_patiently(from: &Path, to: &Path) -> io::Result<()> {
    let mut wait = Duration::from_millis(10);
    loop {
        let moved = step("move", from, to).and_then(|()| std::fs::rename(from, to));
        match moved {
            Err(e) if held(&e) && wait < Duration::from_secs(1) => {
                let _ = step("wait", from, to);
                std::thread::sleep(wait);
                wait *= 2;
            }
            r => return r,
        }
    }
}

/// Tells a test of a step of a move, which it can have fail.
#[cfg_attr(
    not(test),
    allow(clippy::unnecessary_wraps, clippy::missing_const_for_fn)
)]
fn step(what: &str, from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    return tests::ON_STEP
        .with_borrow_mut(|on| on.as_mut().map_or(Ok(()), |on| on(what, from, to)));
    #[cfg(not(test))]
    {
        let _ = (what, from, to);
        Ok(())
    }
}

/// Whether a move failed because another program holds a file: Windows says
/// access denied, a sharing violation or a lock violation.
fn held(e: &io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// Puts the names of the folder of `file` on the disk, where the system
/// lets a folder be asked to.
fn sync_folder(file: &Path) {
    #[cfg(unix)]
    {
        let folder = file.parent().filter(|p| !p.as_os_str().is_empty());
        if let Ok(folder) = File::open(folder.unwrap_or(Path::new("."))) {
            let _ = folder.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = file;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Write as _;

    type OnStep = Box<dyn FnMut(&str, &Path, &Path) -> io::Result<()>>;
    thread_local! {
        /// What is asked before a step of a move ([`step`]) on this thread.
        pub(super) static ON_STEP: RefCell<Option<OnStep>> = const { RefCell::new(None) };
    }

    /// `run`, with `on` asked before each step of a move.
    fn with_steps<T>(
        on: impl FnMut(&str, &Path, &Path) -> io::Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        ON_STEP.set(Some(Box::new(on)));
        let r = run();
        ON_STEP.set(None);
        r
    }

    fn refused() -> io::Error {
        io::Error::other("refused by the test")
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oadec-staged-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn staged(path: &Path, bytes: &[u8]) -> Staged {
        let (staged, mut file) = Staged::create(path).unwrap();
        file.write_all(bytes).unwrap();
        staged
    }

    /// The old file has its bytes until the new one is whole, and a file
    /// that is given up leaves it and nothing else.
    #[test]
    fn r19_p1_the_old_file_stays_until_the_new_one_is_moved_onto_it() {
        let dir = temp("one");
        let path = dir.join("out.wav");
        std::fs::write(&path, b"old").unwrap();
        let file = staged(&path, b"new");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(names(&dir).len(), 2);
        drop(file);
        assert_eq!(names(&dir), ["out.wav"]);
        assert_eq!(staged(&path, b"new").discard(), None);
        assert_eq!(names(&dir), ["out.wav"]);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        publish_all(vec![staged(&path, b"new")]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(names(&dir), ["out.wav"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn r19_p1_a_partial_file_is_named_before_the_extension() {
        let name = |s: &str, end| partial_name(Path::new(s), end);
        assert_eq!(name("d/film.wav", false), Path::new("d/film.partial.wav"));
        assert_eq!(name("a.b.L.caf", false), Path::new("a.b.L.partial.caf"));
        assert_eq!(name("d/film", false), Path::new("d/film.partial"));
        assert_eq!(name("film.002", true), Path::new("film.002.partial"));
        // and back
        let whole = |s: &str| whole_name(Path::new(s));
        for file in ["d/film.wav", "d/film", "film.002", "a.b.L.caf"] {
            let names: Vec<PathBuf> = partial_names(Path::new(file)).collect();
            for (k, end) in [(1, false), (1, true), (2, false), (9, true)] {
                assert!(names.contains(&numbered_partial(Path::new(file), end, k)));
            }
            for name in names {
                assert_eq!(whole_name(&name).as_deref(), Some(Path::new(file)));
            }
        }
        for file in [
            "film.wav",
            "film",
            "partial.wav",
            ".partial",
            "a.partial-1.wav",
        ] {
            assert_eq!(whole(file), None, "{file}");
        }
        assert_eq!(whole("a.partial-10.wav"), None);
        assert_eq!(whole("a.PARTIAL.wav").is_some(), cfg!(windows));
    }

    /// A partial file takes the place of an earlier one, never that of the
    /// input or of a folder, and the name asked for keeps what it had.
    #[test]
    fn r19_p1_a_partial_file_passes_over_a_name_it_may_not_take() {
        let dir = temp("partial");
        let path = dir.join("out.wav");
        std::fs::write(&path, b"old").unwrap();
        let first = dir.join("out.partial.wav");
        std::fs::write(&first, b"earlier").unwrap();
        let kept = staged(&path, b"half").keep_partial(false, |_| false);
        assert_eq!(kept.as_deref(), Ok(&*first));
        assert_eq!(std::fs::read(&first).unwrap(), b"half");
        let second = dir.join("out.partial-2.wav");
        std::fs::create_dir(&second).unwrap();
        let kept = staged(&path, b"more").keep_partial(false, |name| name == first);
        assert_eq!(kept, Ok(dir.join("out.partial-3.wav")));
        assert_eq!(std::fs::read(&first).unwrap(), b"half");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        // no name to be had: the bytes stay under the name they were made
        let left = staged(&path, b"left").keep_partial(false, |_| true);
        assert!(left.is_ok(), "a new name is not asked about: {left:?}");
        for k in 4..=9 {
            let _ = std::fs::create_dir(dir.join(format!("out.partial-{k}.wav")));
        }
        std::fs::remove_file(dir.join("out.partial-4.wav")).unwrap();
        std::fs::create_dir(dir.join("out.partial-4.wav")).unwrap();
        let left = staged(&path, b"left")
            .keep_partial(false, |_| true)
            .unwrap_err();
        assert_eq!(std::fs::read(left).unwrap(), b"left");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A set whose second file cannot be moved leaves every name as it was,
    /// a name that had no file included, and hands the files back whole.
    #[test]
    fn r19_p1_a_set_that_cannot_be_moved_leaves_the_old_set() {
        let dir = temp("set");
        let path = |n: &str| dir.join(n);
        std::fs::write(path("a"), b"old a").unwrap();
        std::fs::write(path("c"), b"old c").unwrap();
        let files = vec![
            staged(&path("a"), b"new a"),
            staged(&path("b"), b"new b"),
            staged(&path("c"), b"new c"),
        ];
        // a folder at the name once the files are written
        std::fs::remove_file(path("c")).unwrap();
        std::fs::create_dir(path("c")).unwrap();
        std::fs::write(path("c").join("inside"), b"x").unwrap();
        let failed = publish_all(files).unwrap_err();
        assert_eq!(failed.asked, path("c"));
        assert!(failed.lines.is_empty(), "{:?}", failed.lines);
        assert_eq!(std::fs::read(path("a")).unwrap(), b"old a");
        assert!(!path("b").exists());
        let kept: Vec<PathBuf> = failed
            .files
            .into_iter()
            .map(|f| f.keep_partial(false, |_| false).unwrap())
            .collect();
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"new a");
        assert_eq!(std::fs::read(&kept[1]).unwrap(), b"new b");
        assert_eq!(
            names(&dir),
            ["a", "a.partial", "b.partial", "c", "c.partial"]
        );
        // and one that can be moved leaves nothing beside it
        std::fs::remove_dir_all(path("c")).unwrap();
        publish_all(vec![staged(&path("a"), b"1"), staged(&path("b"), b"2")]).unwrap();
        assert_eq!(std::fs::read(path("a")).unwrap(), b"1");
        assert_eq!(std::fs::read(path("b")).unwrap(), b"2");
        assert_eq!(
            names(&dir),
            ["a", "a.partial", "b", "b.partial", "c.partial"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The other name of a file with two keeps the old bytes.
    #[test]
    fn r19_p1_a_hard_link_keeps_the_old_file_under_its_other_name() {
        let dir = temp("hard");
        std::fs::write(dir.join("other"), b"old").unwrap();
        std::fs::hard_link(dir.join("other"), dir.join("out")).unwrap();
        publish_all(vec![staged(&dir.join("out"), b"new")]).unwrap();
        assert_eq!(std::fs::read(dir.join("out")).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("other")).unwrap(), b"old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file closed to writing is refused before a byte is written.
    #[test]
    fn r19_p1_a_read_only_file_is_refused_at_once() {
        let dir = temp("read-only");
        let path = dir.join("out");
        std::fs::write(&path, b"old").unwrap();
        let mut permissions = path.metadata().unwrap().permissions();
        let writable = permissions.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
        // a superuser writes to it all the same
        if File::options().write(true).open(&path).is_err() {
            let e = Staged::create(&path).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(names(&dir), ["out"]);
        }
        std::fs::set_permissions(&path, writable).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder in the place of the file, and a folder that is not there,
    /// are refused as they are met.
    #[test]
    fn r19_p1_a_folder_and_a_missing_folder_are_refused() {
        let dir = temp("folder");
        assert!(Staged::create(&dir).is_err());
        let e = Staged::create(&dir.join("gone").join("out")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert!(names(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn r19_p1_the_null_device_is_written_as_it_is_opened() {
        let null = Path::new(if cfg!(windows) { "NUL" } else { "/dev/null" });
        let file = staged(null, b"gone");
        assert!(file.is_direct());
        publish_all(vec![file]).unwrap();
    }

    /// The link stays and leads to the new file; one that leads nowhere yet
    /// makes the file it names.
    #[cfg(unix)]
    #[test]
    fn r19_p1_a_symbolic_link_is_followed_and_stays() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = temp("symlink");
        std::fs::create_dir(dir.join("real")).unwrap();
        let real = dir.join("real/out");
        std::fs::write(&real, b"old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.join("link");
        symlink("real/out", &link).unwrap();
        publish_all(vec![staged(&link, b"new")]).unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(real.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        let dangling = dir.join("dangling");
        symlink("real/made", &dangling).unwrap();
        publish_all(vec![staged(&dangling, b"made")]).unwrap();
        assert_eq!(std::fs::read(dir.join("real/made")).unwrap(), b"made");
        symlink("loop", dir.join("loop")).unwrap();
        assert!(Staged::create(&dir.join("loop")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file another program has open and does not let go keeps its bytes:
    /// alone, and as the second of a set whose first was moved.
    #[cfg(windows)]
    #[test]
    fn r19_p1_a_file_held_open_keeps_its_bytes() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp("held");
        let (a, b) = (dir.join("a.wav"), dir.join("b.wav"));
        std::fs::write(&a, b"old a").unwrap();
        std::fs::write(&b, b"old b").unwrap();
        let hold = || {
            File::options()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&b)
                .unwrap()
        };
        let holding = hold();
        for both in [false, true] {
            let mut set = Vec::new();
            if both {
                set.push(staged(&a, b"new a"));
            }
            set.push(staged(&b, b"new b"));
            let failed = publish_all(set).unwrap_err();
            assert_eq!(failed.asked, b);
            assert!(failed.lines.is_empty(), "{:?}", failed.lines);
            drop(failed);
            assert_eq!(std::fs::read(&a).unwrap(), b"old a");
            assert_eq!(std::fs::read(&b).unwrap(), b"old b");
            assert_eq!(names(&dir), ["a.wav", "b.wav"]);
        }
        // and one let go of within the time it is tried again is replaced
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(holding);
        });
        publish_all(vec![staged(&b, b"new b")]).unwrap();
        letting_go.join().unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"new b");
        // a data stream has no name to move onto
        let stream = staged(&dir.join("a.wav:side"), b"side");
        assert!(stream.is_direct());
        drop(stream);
        assert_eq!(std::fs::read(&a).unwrap(), b"old a");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The name an old file is kept under while its set is moved is one that
    /// no file has, with links and on a file system without them.
    #[test]
    fn r19_p1_an_old_file_is_kept_under_a_name_that_is_free() {
        for links in [true, false] {
            let dir = temp("taken");
            let (a, b) = (dir.join("a.wav"), dir.join("b.wav"));
            std::fs::write(&a, b"old a").unwrap();
            std::fs::write(&b, b"old b").unwrap();
            let set = vec![staged(&a, b"new a"), staged(&b, b"new b")];
            // every name the run could come to next is someone's
            let next = NEXT.load(Ordering::Relaxed);
            let pid = std::process::id();
            let taken: Vec<PathBuf> = (next..next + 200)
                .flat_map(|n| {
                    [
                        format!(".oadec-{pid}-{n}.tmp"),
                        format!("a.wav.oadec-old-{pid}-{n}"),
                        format!("b.wav.oadec-old-{pid}-{n}"),
                    ]
                })
                .map(|name| dir.join(name))
                .collect();
            for path in &taken {
                std::fs::write(path, b"someone's").unwrap();
            }
            let on = move |what: &str, _: &Path, _: &Path| {
                if what == "link" && !links {
                    return Err(refused());
                }
                Ok(())
            };
            with_steps(on, || publish_all(set)).unwrap();
            for path in &taken {
                assert_eq!(std::fs::read(path).unwrap(), b"someone's", "{path:?}");
            }
            assert_eq!(names(&dir).len(), taken.len() + 2, "links: {links}");
            assert_eq!(std::fs::read(&a).unwrap(), b"new a");
            assert_eq!(std::fs::read(&b).unwrap(), b"new b");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// Where a set cannot be moved and what was moved cannot be put back, a
    /// line says so of every name that does not have what it had, no byte is
    /// lost, and every path that is told is there.
    #[test]
    fn r19_p1_a_move_that_cannot_be_put_back_is_said_with_the_paths_there_are() {
        for (had_old, links, stuck) in [
            (false, true, "the new file"),
            (true, true, "the new file"),
            (true, false, "the new file"),
            (true, true, "the old file"),
            (true, false, "the old file"),
            (true, false, "both at once"),
        ] {
            let at = format!("old file {had_old}, links {links}, stuck {stuck}");
            let dir = temp("stuck");
            let (a, b) = (dir.join("a.wav"), dir.join("b.wav"));
            if had_old {
                std::fs::write(&a, b"old a").unwrap();
            }
            std::fs::write(&b, b"old b").unwrap();
            let set = vec![staged(&a, b"new a"), staged(&b, b"new b")];
            let (to_a, to_b) = (a.clone(), b.clone());
            let on = move |what: &str, from: &Path, to: &Path| {
                let old = |p: &Path| p.to_string_lossy().contains("oadec-old");
                let refuse = match what {
                    "link" => !links,
                    "move" => match stuck {
                        "the new file" => to == to_b && !old(from) || from == to_a && !old(to),
                        "the old file" => to == to_b && !old(from) || to == to_a && old(from),
                        _ => to == to_a,
                    },
                    _ => false,
                };
                if refuse { Err(refused()) } else { Ok(()) }
            };
            let failed = with_steps(on, || publish_all(set)).unwrap_err();
            let lines = failed.lines.join("\n");
            let kept: Vec<PathBuf> = failed
                .files
                .into_iter()
                .map(|f| f.keep_partial(false, |_| false).unwrap_or_else(|made| made))
                .collect();
            for (path, bytes) in kept.iter().zip([b"new a", b"new b"]) {
                assert_eq!(std::fs::read(path).unwrap(), bytes, "{at}: {path:?}");
            }
            assert_eq!(std::fs::read(&b).unwrap(), b"old b", "{at}");
            assert!(
                !lines.is_empty(),
                "{at}: the set is mixed and no one says so"
            );
            assert!(lines.contains(&a.display().to_string()), "{at}: {lines}");
            if had_old {
                let holds = |n: &String| std::fs::read(dir.join(n)).unwrap() == b"old a";
                let old = names(&dir).into_iter().find(holds).expect(&at);
                assert!(old == "a.wav" || lines.contains(&old), "{at}: {lines}");
                assert!(!old.ends_with(".tmp"), "{at}: a name said to be of no use");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// The empty file that holds the name of an old one goes where the old one
    /// cannot be moved, and is said to be no old file where it stays.
    #[test]
    fn r19_p1_an_empty_file_that_stays_is_not_taken_for_the_old_one() {
        for stays in [false, true] {
            let dir = temp("empty");
            let (a, b) = (dir.join("a.wav"), dir.join("b.wav"));
            std::fs::write(&a, b"old a").unwrap();
            let set = vec![staged(&a, b"new a"), staged(&b, b"new b")];
            let from_a = a.clone();
            let on = move |what: &str, from: &Path, _: &Path| match what {
                "link" => Err(refused()),
                "move" if from == from_a => Err(refused()),
                "remove" if stays => Err(refused()),
                _ => Ok(()),
            };
            let failed = with_steps(on, || publish_all(set)).unwrap_err();
            let lines = failed.lines.clone();
            drop(failed);
            assert_eq!(std::fs::read(&a).unwrap(), b"old a");
            let there = names(&dir);
            if stays {
                assert_eq!(there.len(), 2, "{there:?}");
                assert_eq!(std::fs::read(dir.join(&there[1])).unwrap(), b"");
                assert_eq!(lines.len(), 1, "{lines:?}");
                assert!(lines[0].contains(&there[1]), "{lines:?}");
                assert!(lines[0].contains("is an empty file"), "{lines:?}");
            } else {
                assert_eq!(there, ["a.wav"]);
                assert!(lines.is_empty(), "{lines:?}");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// A partial name that is the input is passed over without the input
    /// being opened to write.
    #[test]
    fn r19_p1_the_input_is_not_opened_to_look_for_a_partial_name() {
        let dir = temp("input-open");
        let input = dir.join("out.partial.wav");
        std::fs::write(&input, b"input").unwrap();
        std::fs::write(dir.join("out.partial-2.wav"), b"earlier").unwrap();
        let file = staged(&dir.join("out.wav"), b"new");
        let opened = std::rc::Rc::new(RefCell::new(Vec::new()));
        let seen = opened.clone();
        let on = move |what: &str, path: &Path, _: &Path| {
            if what == "open" {
                seen.borrow_mut().push(path.to_path_buf());
            }
            Ok(())
        };
        let kept = with_steps(on, || file.keep_partial(false, |name| name == input)).unwrap();
        assert_eq!(kept, dir.join("out.partial-2.wav"));
        assert_eq!(*opened.borrow(), [kept]);
        assert_eq!(std::fs::read(&input).unwrap(), b"input");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A partial name that is closed to writing is passed over.
    #[test]
    fn r19_p1_a_read_only_partial_file_is_not_replaced() {
        let dir = temp("read-only-partial");
        let first = dir.join("out.partial.wav");
        std::fs::write(&first, b"kept").unwrap();
        let writable = first.metadata().unwrap().permissions();
        let mut closed = writable.clone();
        closed.set_readonly(true);
        std::fs::set_permissions(&first, closed).unwrap();
        let kept = staged(&dir.join("out.wav"), b"half").keep_partial(false, |_| false);
        assert_eq!(kept, Ok(dir.join("out.partial-2.wav")));
        assert_eq!(std::fs::read(&first).unwrap(), b"kept");
        std::fs::set_permissions(&first, writable).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What is written as it is opened has no file of this run to remove,
    /// and nothing is said of it.
    #[test]
    fn r19_p1_a_device_that_is_given_up_is_left_alone() {
        let null = Path::new(if cfg!(windows) { "NUL" } else { "/dev/null" });
        assert_eq!(staged(null, b"gone").discard(), None);
        #[cfg(windows)]
        {
            let dir = temp("stream");
            let path = dir.join("out.wav");
            std::fs::write(&path, b"old").unwrap();
            assert_eq!(staged(&dir.join("out.wav:side"), b"side").discard(), None);
            // the unnamed stream of a file is the file
            for name in ["out.wav::$DATA", "out.wav::$data"] {
                let file = staged(&dir.join(name), b"half");
                assert_eq!(std::fs::read(&path).unwrap(), b"old");
                assert_eq!(file.discard(), None);
                assert_eq!(std::fs::read(&path).unwrap(), b"old");
                let kept = staged(&dir.join(name), b"half").keep_partial(false, |_| false);
                assert_eq!(kept, Ok(dir.join("out.partial.wav")));
                publish_all(vec![staged(&dir.join(name), b"new")]).unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), b"new");
                std::fs::write(&path, b"old").unwrap();
            }
            assert_eq!(names(&dir), ["out.partial.wav", "out.wav"]);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// A name that ends as a folder's does makes no file.
    #[test]
    fn r19_p1_the_name_of_a_folder_makes_no_file() {
        let dir = temp("separator");
        std::fs::create_dir(dir.join("there")).unwrap();
        let mut ends = vec!["gone/", "gone//", "gone/.", "there/", "there/..", "there"];
        if cfg!(windows) {
            ends.push("gone\\");
        }
        for end in ends {
            let name = PathBuf::from(format!("{}/{end}", dir.display()));
            assert!(Staged::create(&name).is_err(), "{end}");
            assert_eq!(names(&dir), ["there"], "{end}");
        }
        assert!(Staged::create(Path::new("")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// However another program holds the file, the output is written beside
    /// it, and is moved onto the name once the file is let go of.
    #[cfg(windows)]
    #[test]
    fn r19_p1_a_file_held_in_any_way_is_waited_for() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp("held-how");
        let path = dir.join("out.wav");
        for share in [0x0, 0x1, 0x2, 0x3] {
            std::fs::write(&path, b"old").unwrap();
            let hold = || {
                File::options()
                    .read(true)
                    .share_mode(share)
                    .open(&path)
                    .unwrap()
            };
            let holding = hold();
            let failed = publish_all(vec![staged(&path, b"new")]).unwrap_err();
            assert_eq!(failed.asked, path, "{share}");
            drop((failed, holding));
            assert_eq!(std::fs::read(&path).unwrap(), b"old", "{share}");
            assert_eq!(names(&dir), ["out.wav"], "{share}");
            // let go of between the first try and the next
            let mut holding = Some(hold());
            let file = staged(&path, b"new");
            let on = move |what: &str, _: &Path, _: &Path| {
                if what == "wait" {
                    drop(holding.take());
                }
                Ok(())
            };
            with_steps(on, || publish_all(vec![file])).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"new", "{share}");
        }
        // one that may be deleted as it is read may be replaced too, where
        // the file system can; the name has the one or the other
        for share in [0x5, 0x7] {
            std::fs::write(&path, b"old").unwrap();
            let holding = File::options()
                .read(true)
                .share_mode(share)
                .open(&path)
                .unwrap();
            let moved = publish_all(vec![staged(&path, b"new")]).is_ok();
            drop(holding);
            let want: &[u8] = if moved { b"new" } else { b"old" };
            assert_eq!(std::fs::read(&path).unwrap(), want, "{share}");
            assert_eq!(names(&dir), ["out.wav"], "{share}");
        }
        // a file that is read-only is refused, held or not
        let mut permissions = path.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
        let holding = File::options()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let e = Staged::create(&path).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        drop(holding);
        assert_eq!(names(&dir), ["out.wav"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
