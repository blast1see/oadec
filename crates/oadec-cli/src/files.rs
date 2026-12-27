use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use oadec_engine::output::{OutputGuard, location, mono_file, regular_handle};
use oadec_engine::source::STDIN;
use oadec_spatial::staged::{partial_names, whole_name};

use crate::Command;
use crate::args::{FormatArg, LayoutChangeArg, PresentationArg};
use crate::pipe::STDOUT;
use crate::samples::part_name;

/// Checks file names before an event log or any other destination is opened.
pub(crate) fn check(command: &Command, event_paths: &mut Vec<PathBuf>) -> Result<()> {
    match command {
        Command::Decode {
            file,
            output,
            report,
            format,
            metadata_only,
            pipeline_stats,
            loss_report,
            hrir,
            presentation,
            programme,
            split_mono,
            on_layout_change,
            joc_tap,
            render,
            json,
            events,
            ..
        } => {
            let object = matches!(format, FormatArg::Damf | FormatArg::Adm) && render.is_none();
            let split = *on_layout_change == Some(LayoutChangeArg::Split);
            let mono = *split_mono && render.is_none() && !object;
            let stdout = *json
                || output.as_os_str() == STDOUT
                || report.as_ref().is_some_and(|p| p.as_os_str() == STDOUT)
                || events.as_ref().is_some_and(|p| p.as_os_str() == STDOUT)
                // a decode of E-AC-3 prints its report without being asked
                || regular_handle(&io::stdout())?.is_some();
            let mut reports: Vec<_> = report
                .iter()
                .chain(events)
                .filter(|p| p.as_os_str() != STDOUT)
                .chain(pipeline_stats)
                .chain(loss_report)
                .cloned()
                .collect();

            let mut audio = if matches!(presentation, Some(PresentationArg::All)) {
                (0..oadec_truehd::MAX_PRESENTATIONS)
                    .map(|p| oadec_engine::decode::presentation_file(output, p))
                    .collect()
            } else if matches!(programme, Some(crate::every::ProgrammeArg::All)) {
                (0..8)
                    .map(|p| oadec_engine::decode::programme_file(output, p))
                    .collect()
            } else if let Some(target) = render {
                oadec_engine::render::output_paths(output, *target, *split_mono)
            } else if object {
                crate::events::object_paths(output, *format, *metadata_only)?
            } else if output.as_os_str() != STDOUT {
                vec![output.clone()]
            } else {
                Vec::new()
            };
            let hrir: Vec<_> = hrir
                .iter()
                .flat_map(|path| {
                    let (wave, metadata) = oadec_engine::hrir::files(path);
                    [wave, metadata]
                })
                .collect();

            // Ordinary named-input decodes already protect their single output
            // at open. Their fast path does not need a second filesystem pass.
            // A data stream has a handle of its own, which the open does not
            // see as the input's, so a name with one takes the full check.
            if reports.is_empty()
                && hrir.is_empty()
                && audio.len() == 1
                && file.as_os_str() != STDIN
                && !split
                && !mono
                && !stdout
                && joc_tap.is_none()
                && events.is_none()
                && oadec_engine::output::base_file(output) == output.as_path()
            {
                return Ok(());
            }

            let mut ends = reports.clone();
            ends.push(file.clone());
            ends.extend(hrir.iter().cloned());
            if split || mono {
                let generated = generated_paths(
                    &audio,
                    &ends,
                    split,
                    mono,
                    object.then_some(output.as_path()),
                )?;
                if mono {
                    audio.clear();
                }
                audio.extend(generated);
                if split
                    && object
                    && let Some(report) = loss_report
                {
                    // the report of a part can have the name of a set
                    ends.extend(audio.iter().cloned());
                    reports.extend(
                        generated_paths(std::slice::from_ref(report), &ends, true, false, None)?
                            .into_iter()
                            .filter(|p| p != report),
                    );
                }
            }
            if let Some(dir) = joc_tap {
                // The tap writer only accepts an empty directory. Reserve it
                // against other outputs, including ones that do not yet exist.
                for path in audio.iter().chain(&reports) {
                    if let (Some(path_location), Some(dir_location)) =
                        (location(path)?, location(dir)?)
                        && path_location.ancestors().any(|part| {
                            if cfg!(windows) {
                                part.to_string_lossy().to_lowercase()
                                    == dir_location.to_string_lossy().to_lowercase()
                            } else {
                                part == dir_location
                            }
                        })
                    {
                        anyhow::bail!(
                            "{} is reserved for --joc-tap {}",
                            path.display(),
                            dir.display()
                        );
                    }
                }
            }

            let stdin = file.as_os_str() == STDIN;
            let input = (!stdin).then_some(file.as_path());
            if let Some(log) = events {
                event_paths.extend(audio.iter().chain(&reports).filter(|p| *p != log).cloned());
                event_paths.extend(hrir.iter().cloned());
                event_paths.extend(input.map(Path::to_path_buf));
            }
            // Metadata-only DAMF replaces each directory entry. Two hard
            // links in that set can be replaced independently.
            if object && *metadata_only {
                for path in &audio {
                    check_paths(std::slice::from_ref(path), input, &hrir, stdin, stdout)?;
                }
                for report in &reports {
                    crate::events::distinct(report, &audio)?;
                    partial_names_apart(report, &audio)?;
                }
                for path in &audio {
                    partial_names_apart(path, &reports)?;
                }
                return check_paths(&reports, input, &hrir, stdin, stdout);
            }
            let mut writes = audio;
            writes.extend(reports);
            check_paths(&writes, input, &hrir, stdin, stdout)
        }
        Command::Verify {
            file,
            trace_fifo,
            events,
            ..
        } => {
            let writes: Vec<_> = trace_fifo
                .iter()
                .chain(events.iter().filter(|p| p.as_os_str() != STDOUT))
                .cloned()
                .collect();
            let stdin = file.as_os_str() == STDIN;
            if events.is_some() {
                event_paths.extend(trace_fifo.iter().cloned());
                event_paths.extend((!stdin).then(|| file.clone()));
            }
            check_paths(
                &writes,
                (!stdin).then_some(file.as_path()),
                &[],
                stdin,
                true,
            )
        }
        Command::Info { file, .. }
        | Command::Emdf { file, .. }
        | Command::Oamd { file, .. }
        | Command::Au { file, .. }
        | Command::Eac3Blocks { file, .. }
        | Command::Eac3Fields { file, .. } => {
            let stdin = file.as_os_str() == STDIN;
            check_paths(&[], (!stdin).then_some(file.as_path()), &[], stdin, true)
        }
        Command::AtmosAuthor { scene, output } => check_paths(
            &crate::events::object_paths(output, FormatArg::Damf, false)?,
            Some(scene),
            &[],
            false,
            false,
        ),
        Command::ThdDemux { file, output, core } => {
            let writes: Vec<_> = std::iter::once(output).chain(core).cloned().collect();
            check_paths(&writes, Some(file), &[], false, true)
        }
        Command::Eac3EcplInject {
            file, output, plan, ..
        } => check_paths(
            std::slice::from_ref(output),
            Some(file),
            plan.as_slice(),
            false,
            true,
        ),
        Command::Repair { file, output, .. } => {
            check_paths(std::slice::from_ref(output), Some(file), &[], false, true)
        }
        Command::Eac3JocConfig { file, output, .. }
        | Command::Eac3JocOffset { file, output, .. } => {
            check_paths(std::slice::from_ref(output), Some(file), &[], false, true)
        }
        _ => Ok(()),
    }
}

/// Checks that the files of a command are apart: `writes` from each other and
/// from what is read, the `input` and the `others`. The names a file of
/// `writes` can be kept under as partial are as good as its own, but for the
/// input: a partial file is decoded again to the name it is partial of, and
/// its [`OutputGuard`] has it passed over.
fn check_paths(
    writes: &[PathBuf],
    input: Option<&Path>,
    others: &[PathBuf],
    stdin: bool,
    stdout: bool,
) -> Result<()> {
    let inputs: Vec<&Path> = others.iter().map(PathBuf::as_path).chain(input).collect();
    let in_file = if stdin {
        regular_handle(&io::stdin())?
    } else {
        None
    };
    let out_file = if stdout {
        regular_handle(&io::stdout())?
    } else {
        None
    };
    let redirected_in = in_file
        .as_ref()
        .map(OutputGuard::for_open_input)
        .transpose()?;
    let redirected_out = out_file
        .as_ref()
        .map(OutputGuard::for_open_input)
        .transpose()?;
    if let (Some(input), Some(output)) = (&in_file, &out_file)
        && OutputGuard::same_open_file(input, output)?
    {
        anyhow::bail!("standard output is redirected to the standard input file");
    }
    if let Some(output) = &redirected_out {
        for path in &inputs {
            output
                .check_open_target(path)
                .with_context(|| format!("checking standard output against {}", path.display()))?;
        }
    }
    for (index, path) in writes.iter().enumerate() {
        for input in &inputs {
            OutputGuard::check_distinct(path, input).map_err(|error| {
                if error.kind() == io::ErrorKind::InvalidInput {
                    anyhow::anyhow!(
                        "{} is the input file {}: {error}",
                        path.display(),
                        input.display()
                    )
                } else {
                    error.into()
                }
            })?;
        }
        crate::events::distinct(path, &writes[..index])?;
        partial_names_apart(path, writes.iter().chain(others))?;
        if let Some(input) = &redirected_in {
            input
                .check_open_target(path)
                .with_context(|| format!("checking {} against standard input", path.display()))?;
        }
        if let Some(output) = &redirected_out {
            for name in std::iter::once(path.clone()).chain(partial_names(path)) {
                output.check_open_target(&name).with_context(|| {
                    format!("checking {} against standard output", name.display())
                })?;
            }
        }
    }
    Ok(())
}

/// Checks that none of `others` has a name that partial output of `path` is
/// kept under.
fn partial_names_apart<'a>(
    path: &Path,
    others: impl IntoIterator<Item = &'a PathBuf>,
) -> Result<()> {
    for other in others {
        // as it is named, and as a link leads to it
        for name in [Some(other.clone()), location(other).ok().flatten()] {
            if let Some(whole) = name.as_deref().and_then(whole_name)
                && OutputGuard::check_distinct(path, &whole).is_err()
            {
                anyhow::bail!(
                    "{} is a name partial output of {} is kept under",
                    other.display(),
                    path.display()
                );
            }
        }
    }
    Ok(())
}

/// A numbered part or channel file can collide with an existing alias or
/// with a new sidecar. Look only at names in the output directory or named
/// elsewhere on the command line. The writers choose the actual parts and
/// channels after reading the stream.
fn generated_paths(
    bases: &[PathBuf],
    named: &[PathBuf],
    split: bool,
    mono: bool,
    object: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for base in bases {
        let parent = base
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut names = named.to_vec();
        match std::fs::read_dir(parent) {
            Ok(entries) => {
                for entry in entries {
                    names.push(entry?.path());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        // the partial file of a part or a channel stands for it
        names.extend(
            names
                .iter()
                .filter_map(|name| whole_name(name))
                .collect::<Vec<_>>(),
        );
        for path in names {
            let base_path = oadec_engine::output::base_file(&path);
            let Some(name) = base_path.file_name() else {
                continue;
            };
            let name = name.to_string_lossy();
            let mut parts = Vec::new();
            if !split || mono {
                parts.push(base.clone());
            }
            if split {
                for part in name
                    .split('.')
                    .filter_map(|s| s.parse::<usize>().ok())
                    .filter(|&k| k > 1)
                {
                    if let Some(object) = object {
                        let stem = object.file_name().unwrap_or_default().to_string_lossy();
                        let file = base.file_name().unwrap_or_default().to_string_lossy();
                        let suffix = file
                            .strip_prefix(stem.as_ref())
                            .expect("object output suffix");
                        parts.push(base.with_file_name(format!("{stem}.{part:03}{suffix}")));
                    } else {
                        parts.push(part_name(base, part));
                    }
                }
            }
            for part in parts {
                if mono {
                    for label in name.split('.') {
                        if is_channel_label(label) {
                            add_matching(&mut paths, mono_file(&part, label), &name);
                        }
                    }
                } else {
                    add_matching(&mut paths, part, &name);
                }
            }
        }
    }
    Ok(paths)
}

fn add_matching(paths: &mut Vec<PathBuf>, candidate: PathBuf, name: &str) {
    if candidate
        .file_name()
        .map(|s| s.to_string_lossy())
        .is_some_and(|s| {
            if cfg!(windows) {
                s.eq_ignore_ascii_case(name)
            } else {
                s.as_ref() == name
            }
        })
        && !paths.iter().any(|path| {
            if cfg!(windows) {
                path.to_string_lossy()
                    .eq_ignore_ascii_case(&candidate.to_string_lossy())
            } else {
                path == &candidate
            }
        })
    {
        paths.push(candidate);
    }
}

// Channel suffixes come from the codec's speaker names, its numbered
// object/spatial channels, or the writer's fallback for unnamed channels.
fn is_channel_label(label: &str) -> bool {
    let mut components = label.split('-');
    let name = components.next().unwrap_or_default();
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !components.all(digits) {
        return false;
    }
    let same = |a: &str, b: &str| {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    [
        "L", "R", "C", "LFE", "LFE2", "Ls", "Rs", "Lss", "Rss", "Lb", "Rb", "Lrs", "Rrs", "Tfl",
        "Tfr", "Tsl", "Tsr", "Tbl", "Tbr", "Lsc", "Rsc", "Cb", "Tc", "Lsd", "Rsd", "Lw", "Rw",
        "Tfc", "Lc", "Rc", "Cs", "Ts", "Vhl", "Vhr", "Vhc", "Lts", "Rts", "S", "Ch1", "Ch2",
    ]
    .iter()
    .any(|label| same(name, label))
        || ["obj", "ch", "M", "U", "L", "Z"].iter().any(|prefix| {
            name.split_at_checked(prefix.len())
                .is_some_and(|(head, tail)| same(head, prefix) && digits(tail))
        })
}
