mod checkpoint;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod dev;
mod edition;
mod source_map;

use scriptorium_core::{
    Input, Result, SourceIoError,
    tangle::{self, Outcome, Selection},
};
use std::{path::PathBuf, process::ExitCode};

fn argument(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String> {
    args.next()
        .filter(|value| !value.starts_with("--"))
        .ok_or_else(|| format!("{option} requires a value").into())
}

fn run() -> Result<u8> {
    let mut positional = false;
    let mut args = std::env::args()
        .skip(1)
        .flat_map(move |arg| {
            if arg == "--" {
                positional = true;
            }
            if !positional
                && let Some((option, value)) = arg.split_once('=')
                && matches!(
                    option,
                    "--format" | "--theme" | "--only" | "--output" | "--dir" | "--source-map"
                )
            {
                return [Some(option.to_owned()), Some(value.to_owned())];
            }
            [Some(arg), None]
        })
        .flatten();
    let verb = args.next().ok_or("expected tangle, build, render or dev")?;
    if matches!(verb.as_str(), "-V" | "--version") {
        println!("scriptorium {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if matches!(verb.as_str(), "-h" | "--help") {
        println!(
            "usage: scriptorium [-h] [--version] {{render,tangle,build,dev,self}} ...\n\n  render   render a Markdown file to PDF or HTML\n  tangle   extract export= code blocks to source files\n  build    render a project manifest\n  dev      preview edits and export a complete PDF\n  self update  show manual upgrade guidance"
        );
        return Ok(0);
    }
    if verb == "self" && args.next().as_deref() == Some("update") {
        return Err("Scriptorium requires a manual upgrade. Verify the new archive's SHA-256 and install it in a fresh directory. Cargo users can rebuild with cargo install --locked --path crates/scriptorium.".into());
    }
    if verb == "dev" {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        return dev::run(args);
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        return Err("dev is unavailable on this target".into());
    }
    let tangle = verb == "tangle";
    if !tangle && !matches!(verb.as_str(), "build" | "render") {
        return Err(format!("unknown command '{verb}'").into());
    }
    let mut source = None;
    let mut root = None;
    let mut label = None;
    let mut list = false;
    let mut all = false;
    let mut test = false;
    let mut no_execute = false;
    let mut frozen = false;
    let mut policy = None;
    let mut html = false;
    let mut output = None;
    let mut map_path = None;
    let mut theme = None;
    let mut only = Vec::new();
    let mut format = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                if tangle {
                    println!(
                        "usage: scriptorium tangle [-h] [-d DIR] [--test] [--list-checkpoints | --checkpoint LABEL | --all-checkpoints] INPUT\n\n  -h, --help\n  -d DIR, --dir DIR\n  --test  check idempotency, write nothing\n  --list-checkpoints\n  --checkpoint LABEL\n  --all-checkpoints"
                    );
                } else {
                    println!(
                        "usage: scriptorium {verb} [-h] [-o PATH] [--no-execute | --frozen] [--theme THEME] [--html] [--source-map PATH] [--freeze-policy PATH] [--only NAME] [--format {{pdf,html,docs}}] INPUT\n\n  -h, --help\n  -o PATH, --output PATH\n  --no-execute  do not run code blocks\n  --frozen      use recorded execution results\n  --theme THEME\n  --html        write a single HTML document\n  --freeze-policy PATH  The CLI checks frozen results against trusted JSON with --frozen and --source-map.\n  --source-map PATH  The CLI writes block origins and diagnostics to a new JSON file.\n  --only NAME   build only this project output (repeatable)\n  --format {{pdf,html,docs}}  select a standalone edition (default: pdf)"
                    );
                }
                return Ok(0);
            }
            "--format" if !tangle => {
                let value = argument(&mut args, &arg)?;
                if !matches!(value.as_str(), "pdf" | "html" | "docs") {
                    return Err(
                        format!("invalid format '{value}'; expected pdf, html or docs").into(),
                    );
                }
                format = Some(value);
            }
            "--list-checkpoints" if tangle && !list => list = true,
            "--all-checkpoints" if tangle && !all => all = true,
            "--checkpoint" if tangle && label.is_none() => label = Some(argument(&mut args, &arg)?),
            value if tangle && label.is_none() && value.starts_with("--checkpoint=") => {
                label = Some(value["--checkpoint=".len()..].to_owned());
            }
            "-d" | "--dir" if tangle && root.is_none() => {
                root = Some(PathBuf::from(argument(&mut args, &arg)?))
            }
            "--test" if tangle && !test => test = true,
            "--no-execute" if !tangle => no_execute = true,
            "--freeze-policy" if !tangle && policy.is_none() => {
                policy = Some(argument(&mut args, &arg)?)
            }
            "--frozen" if !tangle => frozen = true,
            "--only" if !tangle => only.push(argument(&mut args, &arg)?),
            "--source-map" if !tangle && map_path.is_none() => {
                map_path = Some(PathBuf::from(argument(&mut args, &arg)?))
            }
            "--html" if !tangle && !html => html = true,
            "-o" | "--output" if !tangle && output.is_none() => {
                output = Some(PathBuf::from(argument(&mut args, &arg)?))
            }
            "--theme" if !tangle && theme.is_none() => theme = Some(argument(&mut args, &arg)?),
            "--" if source.is_none() => {
                source = Some(PathBuf::from(args.next().ok_or("missing input")?));
                if args.next().is_some() {
                    return Err("unexpected argument after input".into());
                }
            }
            value if !value.starts_with('-') && source.is_none() => source = Some(value.into()),
            _ => return Err(format!("unexpected argument '{arg}'").into()),
        }
    }
    if usize::from(list) + usize::from(all) + usize::from(label.is_some()) > 1 {
        return Err("checkpoint selectors are mutually exclusive".into());
    }
    if list && (test || root.is_some()) {
        return Err("--list-checkpoints accepts neither --test nor -d".into());
    }
    let source = source.ok_or("missing input")?;
    let mut report = map_path.as_ref().map(|_| source_map::Report::new());
    if let Some(path) = &map_path {
        if path.try_exists()? {
            return Err("source map path already exists".into());
        }
    }
    let loaded = if report.is_some() {
        Input::load_mapped(&source)
    } else {
        Input::load(&source)
    };
    let mut input = match loaded {
        Ok(input) => input,
        Err(error) => {
            if let (Some(mut report), Some(path)) = (report, map_path) {
                report.diagnostic("error", None, &error.to_string());
                report.write(&path, false)?;
            }
            if !error.is::<SourceIoError>() {
                return Err(error);
            }
            eprintln!("{error}");
            return Ok(1);
        }
    };
    if let Some(path) = policy {
        if !frozen || report.is_none() {
            return Err("--freeze-policy requires --frozen and --source-map".into());
        }
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
        if value["version"] != 1 || !value["cells"].is_array() {
            return Err("Invalid freeze policy".into());
        }
        input.freeze_policy = Some(value);
    }
    let project = matches!(
        source.extension().and_then(|ext| ext.to_str()),
        Some("yaml" | "yml")
    );
    if !tangle {
        if verb == "build" && !project {
            return Err("expected a project manifest".into());
        }
        let execution = match (no_execute, frozen) {
            (true, true) => return Err("--no-execute and --frozen are mutually exclusive".into()),
            (true, false) => None,
            (false, true) => Some(scriptorium_core::Execution::Frozen),
            _ => Some(scriptorium_core::Execution::Run),
        };
        let result = edition::render(
            input,
            edition::Request {
                source,
                project,
                output,
                theme,
                only,
                html,
                format,
                execution,
                report: report.as_mut(),
            },
        );
        if let (Some(mut report), Some(path)) = (report, map_path) {
            if let Err(error) = &result {
                report.diagnostic("error", None, &error.to_string());
            }
            report.write(&path, result.is_ok())?;
        }
        result?;
        return Ok(0);
    }
    let selection = match (list, all, label.as_deref()) {
        (true, _, _) => Selection::List,
        (_, true, _) => Selection::All,
        (_, _, Some(label)) => Selection::One(label),
        _ => Selection::Final,
    };
    let root = root.unwrap_or_else(|| {
        if project {
            input.asset_base.clone()
        } else {
            PathBuf::from(".")
        }
    });
    let requests = [(selection, root)];
    match tangle::extract(&input, project, &requests, test)? {
        Outcome::Labels(labels) => {
            for label in labels {
                println!("{label}");
            }
        }
        Outcome::Files(paths) => {
            if !project && matches!(selection, Selection::Final) {
                if test {
                    println!("tangle: up to date");
                } else {
                    println!("tangled {} file(s):", paths.len());
                    for path in paths {
                        println!("  {}", path.display());
                    }
                }
            } else if !test {
                for path in paths {
                    println!("{}", path.display());
                }
            }
        }
        Outcome::Drift(paths) => {
            if !project && matches!(selection, Selection::Final) {
                let paths = paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>();
                eprintln!("tangle drift: {}", paths.join(", "));
            } else {
                for path in paths {
                    println!("{}", path.display());
                }
            }
            return Ok(1);
        }
    }
    Ok(0)
}

fn main() -> ExitCode {
    match run() {
        Ok(status) => ExitCode::from(status),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
