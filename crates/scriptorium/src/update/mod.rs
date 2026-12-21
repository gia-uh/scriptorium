mod archive;
mod metadata;
mod ownership;
mod transaction;
mod transport;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_access;

use transport::Profile;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const REPOSITORY: &str = "gia-uh/scriptorium";
const TARGET: &str = env!("SCRIPTORIUM_TARGET");
const EXECUTABLE: &str = if cfg!(windows) {
    "scriptorium.exe"
} else {
    "scriptorium"
};

pub(crate) fn before_command() -> Result<Option<u8>> {
    let mut args = std::env::args_os().skip(1);
    let verb = args.next();
    let update = verb.as_deref() == Some("self".as_ref());
    let probe = verb.as_deref() == Some("--internal-update-probe".as_ref());
    if update && (args.next().as_deref() != Some("update".as_ref()) || args.next().is_some()) {
        return Err("Usage: scriptorium self update".into());
    }
    let image = std::env::current_exe()?;
    #[cfg(windows)]
    if update
        || verb.as_deref() == Some("--internal-update-helper".as_ref())
        || [transaction::JOURNAL, windows::HANDOFF, windows::OUTCOME]
            .iter()
            .any(|name| image.with_file_name(name).symlink_metadata().is_ok())
    {
        windows_access::check_path_components(&image)?;
    }
    #[cfg(windows)]
    let image = image.canonicalize()?;
    #[cfg(windows)]
    if verb.as_deref() == Some("--internal-update-helper".as_ref()) {
        let id = args
            .next()
            .ok_or("The helper requires its transaction identifier.")?;
        if args.next().is_some() {
            return Err("The helper accepts only its transaction identifier.".into());
        }
        let profile = Profile::embedded()?.ok_or("This build has no release public key.")?;
        return Ok(Some(windows::helper(
            &image,
            id.to_str()
                .ok_or("Invalid update transaction identifier.")?,
            &profile,
        )?));
    }
    if verb.as_deref() == Some("--internal-install-receipt".as_ref()) {
        let channel = if cfg!(windows) { "powershell" } else { "shell" };
        if args.next().as_deref() != Some(channel.as_ref()) || args.next().is_some() {
            return Err("Invalid installation receipt channel.".into());
        }
        let path = image.canonicalize()?;
        let receipt = ownership::Receipt {
            schema: 1,
            repo: REPOSITORY.into(),
            channel: channel.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            target: TARGET.into(),
            sha256: ownership::hash(&path)?,
            path,
        };
        println!("{}", serde_json::to_string(&receipt)?);
        return Ok(Some(0));
    }
    let profile = Profile::embedded()?;
    if probe {
        let profile = profile
            .as_ref()
            .ok_or("This build has no release public key.")?;
        if args.next().is_some() {
            return Err("Unexpected argument to the update preflight.".into());
        }
        transaction::probe(&image, profile)?;
        return Ok(Some(0));
    }
    transaction::dispatch(&image, update, profile.as_ref())
}

#[cfg(feature = "staging-update")]
fn checkpoint(label: &str) {
    if std::env::var("SCRIPTORIUM_STAGING_PAUSE").as_deref() != Ok(label) {
        return;
    }
    eprintln!("staging update checkpoint {label}");
    if let Some(path) = std::env::var_os("SCRIPTORIUM_STAGING_PAUSE_FILE") {
        let _ = std::fs::write(path, std::process::id().to_string());
    }
    // The isolated integration fixture terminates this process at this point.
    std::thread::sleep(std::time::Duration::from_secs(120));
}

#[cfg(not(feature = "staging-update"))]
fn checkpoint(_: &str) {}
