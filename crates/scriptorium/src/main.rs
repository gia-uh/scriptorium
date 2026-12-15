use scriptorium_core::{
    Input, Result,
    tangle::{self, Outcome, Selection},
};
use std::{path::PathBuf, process::ExitCode};

fn argument(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String> {
    args.next()
        .filter(|value| !value.starts_with("--"))
        .ok_or_else(|| format!("{option} requires a value").into())
}

fn run() -> Result<u8> {
    let mut args = std::env::args().skip(1);
    let verb = args.next().ok_or("expected tangle, build or render")?;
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
    let mut html = false;
    let mut output = None;
    let mut theme = None;
    let mut only = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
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
            "--frozen" if !tangle => frozen = true,
            "--only" if !tangle => only.push(argument(&mut args, &arg)?),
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
    let input = Input::load(&source)?;
    let project = matches!(
        source.extension().and_then(|ext| ext.to_str()),
        Some("yaml" | "yml")
    );
    let requests = if tangle {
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
        vec![(selection, root)]
    } else {
        if html {
            let path = output.unwrap_or_else(|| {
                if project {
                    input.asset_base.join("book.html")
                } else {
                    source.with_extension("html")
                }
            });
            if !only.is_empty() {
                return Err("--html and --only are mutually exclusive".into());
            }
            let execution = match (no_execute, frozen) {
                (true, true) => {
                    return Err("--no-execute and --frozen are mutually exclusive".into());
                }
                (true, false) => None,
                (false, true) => Some(scriptorium_core::Execution::Frozen),
                _ => Some(scriptorium_core::Execution::Run),
            };
            let publication = scriptorium_core::compile_with_execution(
                input,
                &scriptorium_core::Options {
                    theme,
                    ..Default::default()
                },
                execution,
            )?;
            std::fs::write(path, publication.html()?)?;
            for warning in publication.warnings {
                eprintln!("{warning}");
            }
            return Ok(0);
        }
        if !project {
            return Err("expected a project manifest".into());
        }
        for name in &only {
            if !input.outputs.contains_key(name.as_str()) {
                return Err(format!("unknown output '{name}'").into());
            }
        }
        if output.is_some() || theme.is_some() || frozen {
            return Err("-o, --theme and --frozen require --html".into());
        }
        let mut requests = Vec::new();
        for (name, spec) in &input.outputs {
            let name = name.as_str().unwrap();
            if !only.is_empty() && !only.iter().any(|value| value == name) {
                continue;
            }
            if spec["format"].as_str() != Some("tangle") {
                return Err(format!("output '{name}' requires an edition renderer").into());
            }
            let mode = if spec["checkpoints"].as_bool() == Some(true) {
                Selection::All
            } else {
                Selection::Final
            };
            requests.push((mode, input.asset_base.join(spec["dir"].as_str().unwrap())));
        }
        requests
    };
    match tangle::extract(&input, project, &requests, test)? {
        Outcome::Labels(labels) => {
            for label in labels {
                println!("{label}");
            }
        }
        Outcome::Files(paths) => {
            if !test {
                for path in paths {
                    println!("{}", path.display());
                }
            }
        }
        Outcome::Drift(paths) => {
            for path in paths {
                println!("{}", path.display());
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
