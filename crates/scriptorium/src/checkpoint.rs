use scriptorium_core::{Input, Result, tangle, web::Files};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
};

pub(crate) type Markers = BTreeMap<(usize, usize), String>;

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn file_name(path: &std::path::Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid filename {}", path.display()).into())
}

pub(crate) fn prepare(input: &Input, downloads: bool) -> Result<(Markers, Files)> {
    let markers = tangle::checkpoints(input)?;
    let mut markup = BTreeMap::new();
    let mut files = Files::new();
    if markers.is_empty() {
        return Ok((markup, files));
    }
    let project = matches!(
        input.path.extension().and_then(|value| value.to_str()),
        Some("yaml" | "yml")
    );
    let scratch = tempfile::tempdir()?;
    for (number, marker) in markers.into_iter().enumerate() {
        let source = &input.sources[marker.origin.occurrence].path;
        let chapter = file_name(source)?;
        let stem = source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or("invalid chapter stem")?;
        let (selector, command) = if project {
            let selector = format!("{stem}/{}", marker.label);
            let name = file_name(&input.path)?;
            let command = format!(
                "scriptorium tangle --checkpoint={} -- {}",
                quote(&selector),
                quote(&format!("./{name}"))
            );
            (selector, command)
        } else {
            let command = format!(
                "scriptorium tangle --checkpoint {} -- {}",
                quote(&marker.label),
                quote(&format!("./{chapter}"))
            );
            (marker.label.clone(), command)
        };
        let destination = scratch.path().join(number.to_string());
        let tangle::Outcome::Files(paths) = tangle::extract(
            input,
            project,
            &[(tangle::Selection::One(&selector), destination.clone())],
            false,
        )?
        else {
            unreachable!("selected extraction returns files");
        };
        let label = html(&marker.label);
        let description = if marker.description.trim().is_empty() {
            label.clone()
        } else {
            html(marker.description.trim())
        };
        let mut link = String::new();
        if downloads {
            let (name, bytes) = if let [path] = paths.as_slice() {
                (
                    file_name(path)?.to_owned(),
                    fs::read(destination.join(path))?,
                )
            } else {
                let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
                for path in &paths {
                    let member = path
                        .to_str()
                        .ok_or("invalid ZIP member path")?
                        .replace(std::path::MAIN_SEPARATOR, "/");
                    archive.start_file(member, zip::write::SimpleFileOptions::default())?;
                    archive.write_all(&fs::read(destination.join(path))?)?;
                }
                (format!("{label}.zip"), archive.finish()?.into_inner())
            };
            let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes())
                .collect::<String>()
                .replace('+', "%20");
            let path = format!("downloads/{number}/{encoded}");
            // Keep the URL encoding in the link and the literal filename on disk.
            files.insert(format!("downloads/{number}/{name}"), bytes);
            link = format!(
                "<p><a href=\"{path}\" download=\"{}\">Download {}</a></p>",
                html(&name),
                html(&name)
            );
        }
        let directory = if project {
            "manifest directory"
        } else {
            "chapter directory"
        };
        markup.insert((marker.origin.occurrence, marker.origin.first_line), format!(
            "<aside class=\"checkpoint\" id=\"checkpoint-{}-{label}\"><p><strong>{description}</strong></p><p>{} · {label} · POSIX shell in the {directory}</p><pre><code>{}</code></pre>{link}</aside>",
            marker.origin.occurrence + 1, html(chapter), html(&command)
        ));
    }
    Ok((markup, files))
}
