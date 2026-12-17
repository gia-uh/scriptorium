mod access;
mod compiled;
#[cfg(target_os = "linux")]
mod files;
#[cfg(not(target_os = "linux"))]
#[path = "portable_files.rs"]
mod files;
mod frame;
mod http;
mod identity;
mod launch;
mod observation;
mod schedule;
mod server;
mod snapshot;
#[cfg(target_os = "linux")]
mod watch;
#[cfg(target_os = "macos")]
#[path = "macos_watch.rs"]
mod watch;
#[cfg(windows)]
#[path = "windows_watch.rs"]
mod watch;

use scriptorium_core::{Execution, Result};
use std::path::PathBuf;

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<u8> {
    let mut input = None::<PathBuf>;
    let mut port = 0;
    let mut execution = Some(Execution::Run);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "-h" | "--help" => {
                println!("usage: scriptorium dev [INPUT] [--port PORT] [--no-execute | --frozen]");
                return Ok(0);
            }
            "--port" => {
                let value = crate::argument(&mut args, &argument)?;
                port = value
                    .parse()
                    .map_err(|_| format!("invalid port {value:?}"))?;
            }
            value if value.starts_with("--port=") => {
                let value = &value["--port=".len()..];
                port = value
                    .parse()
                    .map_err(|_| format!("invalid port {value:?}"))?;
            }
            "--no-execute" if execution == Some(Execution::Run) => execution = None,
            "--frozen" if execution == Some(Execution::Run) => execution = Some(Execution::Frozen),
            "--" if input.is_none() => {
                input = Some(args.next().ok_or("missing input")?.into());
                if args.next().is_some() {
                    return Err("unexpected argument after input".into());
                }
            }
            value if !value.starts_with('-') && input.is_none() => input = Some(value.into()),
            _ => return Err(format!("unexpected argument {argument:?}").into()),
        }
    }
    let input = input.unwrap_or_else(|| PathBuf::from("scriptorium.yaml"));
    if !matches!(
        input.extension().and_then(|extension| extension.to_str()),
        Some("md" | "markdown" | "yaml" | "yml")
    ) {
        return Err("dev input must be Markdown or YAML".into());
    }
    let source = input
        .canonicalize()
        .map_err(|error| format!("{}: {error}", input.display()))?;
    if !source.is_file() {
        return Err("dev input must be a regular file".into());
    }
    server::run(source, port, execution)?;
    Ok(0)
}
mod print_assets;

#[cfg(all(test, any(target_os = "macos", windows)))]
mod native_tests {
    use super::{
        files::Grant,
        watch::{Observation, Watch},
    };
    use std::{
        ffi::OsStr,
        fs,
        path::Path,
        thread,
        time::{Duration, Instant},
    };

    pub(super) fn observed(watch: &Watch, predicate: impl Fn(&Observation) -> bool) {
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            if watch.drain().unwrap().iter().any(&predicate) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("native watcher did not deliver the expected change");
    }

    #[test]
    fn native_watcher_observes_writes_and_directory_replacement() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().canonicalize().unwrap();
        let project = base.join("project");
        fs::create_dir(&project).unwrap();
        let source = project.join("chapter.md");
        fs::write(&source, "first").unwrap();
        let watch = Watch::new().unwrap();
        watch.add(&base, Some(OsStr::new("project"))).unwrap();
        thread::scope(|scope| {
            scope
                .spawn(|| watch.add(&project, Some(OsStr::new("chapter.md"))).unwrap())
                .join()
                .unwrap();
        });
        fs::write(&source, "second").unwrap();
        observed(&watch, |event| *event == Observation::Change);
        fs::rename(&project, base.join("removed")).unwrap();
        #[cfg(windows)]
        {
            // Windows can report access denied on the moved directory's
            // outstanding request before the parent notification is read.
            let until = Instant::now() + Duration::from_secs(8);
            while Instant::now() < until {
                match watch.drain() {
                    Err(_) => return,
                    Ok(events)
                        if events
                            .iter()
                            .any(|e| matches!(e, Observation::CoverageLost(_))) =>
                    {
                        return;
                    }
                    _ => thread::sleep(Duration::from_millis(20)),
                }
            }
            panic!("native watcher missed directory replacement");
        }
        #[cfg(target_os = "macos")]
        observed(&watch, |event| {
            matches!(event, Observation::CoverageLost(_))
        });
    }

    #[test]
    fn internal_link_and_exact_external_grant_are_distinct() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink as link;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as link;

        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().canonicalize().unwrap();
        let project = base.join("project");
        fs::create_dir(&project).unwrap();
        let external = base.join("explicit.txt");
        fs::write(&external, "external").unwrap();
        fs::write(project.join("chapter.txt"), "internal").unwrap();
        link("chapter.txt", project.join("link.txt")).unwrap();
        let inside = Grant::Root {
            root: &project,
            relative: Path::new("link.txt"),
        };
        assert_eq!(inside.bytes().unwrap(), b"internal");
        link(project.join("chapter.txt"), project.join("absolute.txt")).unwrap();
        assert_eq!(
            Grant::Root {
                root: &project,
                relative: Path::new("absolute.txt")
            }
            .bytes()
            .unwrap(),
            b"internal"
        );
        #[cfg(windows)]
        assert!(
            Grant::Exact(&project.join("chapter.txt:alternate"))
                .bytes()
                .is_err()
        );
        assert_eq!(
            Grant::Exact(&super::snapshot::original_join(&project, "../explicit.txt"))
                .bytes()
                .unwrap(),
            b"external"
        );
        assert!(Grant::Exact(&project.join("link.txt")).bytes().is_err());
        fs::remove_file(project.join("link.txt")).unwrap();
        link("../explicit.txt", project.join("link.txt")).unwrap();
        assert!(inside.bytes().is_err());
    }
}
