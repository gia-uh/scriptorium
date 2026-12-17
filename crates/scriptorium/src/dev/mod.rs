mod access;
#[cfg(target_os = "linux")]
mod compiled;
#[cfg(target_os = "linux")]
mod files;
#[cfg(target_os = "linux")]
mod frame;
#[cfg(target_os = "linux")]
mod http;
mod identity;
#[cfg(target_os = "linux")]
mod launch;
mod schedule;
#[cfg(target_os = "linux")]
mod server;
#[cfg(target_os = "linux")]
mod snapshot;
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
mod print_assets;
