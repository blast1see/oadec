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
//! A device, a pipe and a data stream of a Windows file have no name another
//! file can be moved onto; they are written as they are opened.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Why an output is not the whole of what was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// The input ends inside its last frame or access unit.
    Input,
    /// The output ends where the layout of the stream changed.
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
            Self::Layout => "it ends where the layout of the stream changed",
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

fn numbered_partial(name: &Path, at_the_end: bool, k: usize) -> PathBuf {
    let mark = if k == 1 {
        ".partial".to_string()
    } else {
        format!(".partial-{k}")
    };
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
    /// any work, although only its name would change.
    pub fn create(path: &Path) -> io::Result<(Self, File)> {
        let Some(target) = place(path)? else {
            let file = File::create(path)?;
            let staged = Self {
                asked: path.to_path_buf(),
                target: path.to_path_buf(),
                temp: None,
                file: None,
            };
            return Ok((staged, file));
        };
        let old = match OpenOptions::new().write(true).open(&target) {
            Ok(file) => Some(file.metadata()?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let (temp, file) = beside(&target, old.as_ref())?;
        let mut staged = Self {
            asked: path.to_path_buf(),
            target,
            temp: Some(temp),
            file: None,
        };
        #[cfg(feature = "fails-to-write")]
        let file = if staged
            .asked
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("fails-to-write"))
        {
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
    /// run), or that cannot be moved onto is passed over for the next
    /// number. `Err` is the name the file was made under, where no name
    /// could be had: it is left there, and the caller says so.
    pub fn keep_partial(
        mut self,
        at_the_end: bool,
        refuses: impl Fn(&Path) -> bool,
    ) -> Result<PathBuf, PathBuf> {
        let _ = self.sync();
        let Some(temp) = self.temp.take() else {
            return Ok(self.asked.clone());
        };
        for k in 1..=9 {
            let name = numbered_partial(&self.target, at_the_end, k);
            let free = match name.symlink_metadata() {
                Ok(m) => m.is_file() && !refuses(&name),
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            };
            if free && std::fs::rename(&temp, &name).is_ok() {
                sync_folder(&name);
                return Ok(name);
            }
        }
        Err(temp)
    }

    /// Removes the file made. A line says so where it cannot be removed, as
    /// [`crate::remove_taken_back`] gives it.
    #[must_use]
    pub fn discard(mut self) -> Option<String> {
        self.file = None;
        match self.temp.take() {
            Some(temp) => crate::remove_taken_back(&temp),
            None => crate::remove_taken_back(&self.asked),
        }
    }

    /// Moves the file onto its name. With `keep_old`, the file that was
    /// there is kept under the name handed back, until the set is whole.
    fn move_on(&self, keep_old: bool) -> io::Result<Option<PathBuf>> {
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
        let old = spare_name(&self.target);
        // a second name for the old file, so that its own is never gone; a
        // file system without them has the old file moved
        let linked = std::fs::hard_link(&self.target, &old).is_ok();
        if !linked {
            rename_patiently(&self.target, &old)?;
        }
        match rename_patiently(temp, &self.target) {
            Ok(()) => Ok(Some(old)),
            Err(e) => {
                if linked {
                    let _ = std::fs::remove_file(&old);
                } else {
                    rename_patiently(&old, &self.target)?;
                }
                Err(e)
            }
        }
    }

    /// Takes back what [`Staged::move_on`] did; the line of an old file
    /// that could not be put back says where it is.
    fn move_back(&self, old: Option<PathBuf>) -> Option<String> {
        let temp = self.temp.as_ref()?;
        let back = rename_patiently(&self.target, temp);
        let old = old?;
        let put = back.and_then(|()| rename_patiently(&old, &self.target));
        put.err().map(|e| {
            format!(
                "warning: the file that was at {} could not be put back and is {}: {e}",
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
/// before, and the files are handed back to be kept or dropped.
#[derive(Debug)]
pub struct NotPublished {
    /// The name asked for that could not be had.
    pub asked: PathBuf,
    /// Why.
    pub error: io::Error,
    /// The files of the set, in their order.
    pub files: Vec<Staged>,
    /// A line for each old file that could not be put back.
    pub lines: Vec<String>,
}

/// Moves the files of a set onto their names, in their order, once the
/// bytes of all of them are on the disk. Where one cannot be moved, those
/// moved before it are taken back: the names hold the old set or the new
/// one. A run killed between two moves can leave some of each; the old files
/// are then still beside them.
///
/// # Errors
/// [`NotPublished`], with the files.
pub fn publish_all(mut files: Vec<Staged>) -> Result<(), Box<NotPublished>> {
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
            match file.move_on(set) {
                Ok(kept) => old.push(kept),
                Err(e) => {
                    for (file, kept) in files.iter().zip(old.drain(..)).rev() {
                        lines.extend(file.move_back(kept));
                    }
                    failed = Some((k, e));
                    break;
                }
            }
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
    for old in old.into_iter().flatten() {
        let _ = std::fs::remove_file(old);
    }
    for file in &mut files {
        if file.temp.take().is_some() {
            sync_folder(&file.target);
        }
    }
    Ok(())
}

/// The file the output `path` leads to, or `None` for what no other file
/// can be moved onto.
fn place(path: &Path) -> io::Result<Option<PathBuf>> {
    if has_no_file_name(path) {
        return Ok(None);
    }
    match path.metadata() {
        Ok(m) if m.is_file() || m.is_dir() => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        // a pipe or a device, some of which refuse the question (`NUL`);
        // where it is neither, opening it says what is wrong
        _ => return Ok(None),
    }
    let mut at = path.to_path_buf();
    for _ in 0..40 {
        if !at.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return Ok(Some(at));
        }
        let to = std::fs::read_link(&at)?;
        at = at.parent().unwrap_or(Path::new("")).join(to);
        if has_no_file_name(&at) {
            return Ok(None);
        }
    }
    Err(io::Error::other("too many symbolic links"))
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

/// A name in the folder of `target` that no other run and no other file of
/// this one is given.
fn spare_name(target: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".oadec-{}-{n}.tmp", std::process::id()))
}

/// A new file in the folder of `target`, which on Unix is open to whom the
/// file it is to replace is open to.
fn beside(target: &Path, old: Option<&std::fs::Metadata>) -> io::Result<(PathBuf, File)> {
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
        match std::fs::rename(from, to) {
            Err(e) if held(&e) && wait < Duration::from_secs(1) => {
                std::thread::sleep(wait);
                wait *= 2;
            }
            r => return r,
        }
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
    use std::io::Write as _;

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
}
