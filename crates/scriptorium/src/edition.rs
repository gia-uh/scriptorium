use scriptorium_core::{
    Execution, Input, Options, Publication, Result, compile_with_execution, tangle,
};
use scriptorium_pdf::{PrintInput, PrintSettings, Stylesheet};
use serde_yaml::{Mapping, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) struct Request<'a> {
    pub report: Option<&'a mut crate::source_map::Report>,
    pub source: PathBuf,
    pub project: bool,
    pub output: Option<PathBuf>,
    pub theme: Option<String>,
    pub only: Vec<String>,
    pub html: bool,
    pub format: Option<String>,
    pub execution: Option<Execution>,
}

pub(crate) fn render(input: Input, mut request: Request<'_>) -> Result<()> {
    if let Some(report) = &mut request.report {
        report.identify(&input)?;
    }
    let theme = if request.project { None } else { request.theme };
    if request.html {
        let path = request.output.unwrap_or_else(|| {
            if request.project {
                request.source.with_file_name("book.html")
            } else {
                request.source.with_extension("html")
            }
        });
        let mut publication = compile_with_execution(
            input,
            &Options {
                theme,
                ..Options::default()
            },
            request.execution,
        )?;
        if let Some(report) = request.report {
            report.edition(&mut publication, "html", "html")?;
        }
        fs::write(&path, publication.html()?)?;
        println!("rendered {}", path.display());
        warnings(&publication);
        return Ok(());
    }

    if !request.project {
        let format = request.format.as_deref().unwrap_or("pdf");
        let path = request.output.unwrap_or_else(|| {
            request
                .source
                .with_extension(if format == "pdf" { "pdf" } else { "" })
        });
        return build(
            input,
            &path,
            None,
            format,
            &Value::Null,
            theme,
            request.execution,
            request.report,
        );
    }

    for name in &request.only {
        if !input.outputs.contains_key(name.as_str()) {
            return Err(format!("unknown output '{name}'").into());
        }
    }
    let selected: Vec<_> = input
        .outputs
        .iter()
        .filter_map(|(name, spec)| {
            let name = name.as_str().unwrap();
            (request.only.is_empty() || request.only.iter().any(|wanted| wanted == name))
                .then_some((name, spec))
        })
        .collect();
    if request.output.is_some() && selected.len() > 1 {
        return Err(format!(
            "-o is ambiguous with {} outputs; pick one with --only",
            selected.len()
        )
        .into());
    }
    let mut outputs = Vec::new();
    let mut tangles = Vec::new();
    for (name, spec) in selected {
        let format = spec["format"].as_str().unwrap();
        let key = if format == "pdf" { "file" } else { "dir" };
        let path = match &request.output {
            Some(path) => path.clone(),
            None => input.asset_base.join(
                spec[key]
                    .as_str()
                    .ok_or_else(|| format!("outputs.{name}.{key}: expected a path"))?,
            ),
        };
        if format == "tangle" {
            let mode = if spec["checkpoints"].as_bool() == Some(true) {
                tangle::Selection::All
            } else {
                tangle::Selection::Final
            };
            tangles.push((mode, path.clone()));
        }
        outputs.push((name, spec, format, path));
    }
    if !tangles.is_empty() {
        // Validate the combined destination map before any requested edition writes.
        tangle::extract(&input, true, &tangles, true)?;
    }
    let mut tangles = tangles.into_iter();
    for (name, spec, format, path) in outputs {
        if format == "tangle" {
            let request = tangles.next().unwrap();
            let tangle::Outcome::Files(paths) = tangle::extract(&input, true, &[request], false)?
            else {
                unreachable!("output extraction only returns files");
            };
            for path in paths {
                println!("{}", path.display());
            }
        } else {
            build(
                input.clone(),
                &path,
                Some(name),
                format,
                spec,
                None,
                request.execution,
                request.report.as_deref_mut(),
            )?;
        }
    }
    Ok(())
}

fn mapping(spec: &Value, key: &str) -> Result<Mapping> {
    match &spec[key] {
        Value::Null => Ok(Mapping::new()),
        Value::Mapping(value) => Ok(value.clone()),
        _ => Err(format!("{key}: expected a mapping").into()),
    }
}

fn build(
    mut input: Input,
    path: &Path,
    name: Option<&str>,
    format: &str,
    spec: &Value,
    theme: Option<String>,
    execution: Option<Execution>,
    mut report: Option<&mut crate::source_map::Report>,
) -> Result<()> {
    let (markers, downloads) = crate::checkpoint::prepare(&input, format != "pdf")?;
    if format != "pdf" {
        let mut publication = scriptorium_core::compile_edition(
            input,
            &Options {
                theme,
                variables: mapping(spec, "vars")?,
                screen: true,
                ..Options::default()
            },
            execution,
            &markers,
        )?;
        if let Some(report) = report {
            report.edition(&mut publication, name.unwrap_or(format), format)?;
        }
        let site = scriptorium_core::web::build(&publication, spec, format == "html", downloads)?;
        site.write(path)?;
        let bytes = site.files.values().map(Vec::len).sum::<usize>();
        let version = site
            .version
            .map_or_else(String::new, |version| format!(", version {version}"));
        println!(
            "{}: {}/, {} files, {} KB{version}",
            name.unwrap_or(format),
            path.display(),
            site.files.len(),
            bytes / 1024
        );
        warnings(&publication);
        return Ok(());
    }
    let sheets = stylesheet_paths(&mut input)?;
    let root = print_root(&input.asset_base, &sheets)?;
    let (options, mut stylesheets) = print_options_for_paths(spec, theme, sheets, &root)?;
    let compile = if name.is_some() {
        scriptorium_core::compile_project_print
    } else {
        scriptorium_core::compile_edition
    };
    let mut publication = compile(input, &options, execution, &markers)?;
    if let Some(report) = &mut report {
        report.edition(&mut publication, name.unwrap_or(format), format)?;
    }
    let asset_root = print_asset_root(&publication, &root)?;
    if asset_root != root {
        let prefix = root.strip_prefix(&asset_root)?;
        for sheet in &mut stylesheets {
            sheet.path = print_path(&prefix.join(&sheet.path))?;
        }
    }
    let job = print_job(&publication, stylesheets, &asset_root)?;
    #[cfg(test)]
    tests::record(&job)?;
    let (pdf, pages) = scriptorium_pdf::render_with_page_count(job)?;
    fs::write(path, pdf.bytes)?;
    let prefix = name.map_or_else(|| "rendered ".into(), |name| format!("{name}: "));
    println!("{prefix}{} — {pages} page(s)", path.display());
    warnings(&publication);
    for diagnostic in pdf.diagnostics {
        if let Some(report) = &mut report {
            report.diagnostic("warning", Some(name.unwrap_or(format)), &diagnostic.message);
        }
        eprintln!("  ⚠ {}", diagnostic.message);
    }
    Ok(())
}

fn print_path(path: &Path) -> Result<String> {
    let path = path.to_str().ok_or("print path is not UTF-8")?;
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    Ok(path.to_string())
}

pub(crate) fn print_options(
    input: &mut Input,
    spec: &Value,
    theme: Option<String>,
    staged_root: Option<&Path>,
) -> Result<(Options, Vec<Stylesheet>)> {
    let paths = stylesheet_paths(input)?;
    print_options_for_paths(spec, theme, paths, staged_root.unwrap_or(&input.asset_base))
}

fn stylesheet_paths(input: &mut Input) -> Result<Vec<PathBuf>> {
    let stylesheets = match input.metadata.remove("css") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(values)) => values,
        Some(value) => vec![value],
    };
    stylesheets
        .into_iter()
        .map(|value| {
            let path = value.as_str().ok_or("css must contain paths")?;
            Ok(input.asset_base.join(path).canonicalize()?)
        })
        .collect()
}

fn print_root(asset_base: &Path, sheets: &[PathBuf]) -> Result<PathBuf> {
    // Declared stylesheets retain their own bases, including sibling
    // directories. The PDF crate stages only referenced local resources.
    let root = asset_base
        .ancestors()
        .find(|root| sheets.iter().all(|sheet| sheet.starts_with(root)))
        .ok_or("project and stylesheets must share a local print root")?;
    if root.parent().is_none() && root != asset_base {
        return Err("project and stylesheets must share a local print directory".into());
    }
    Ok(root.to_owned())
}

fn print_asset_root(publication: &Publication, stylesheet_root: &Path) -> Result<PathBuf> {
    let relative_assets: Vec<_> = publication
        .assets
        .iter()
        .filter(|asset| !asset.url.starts_with(['/', '#']) && url::Url::parse(&asset.url).is_err())
        .collect();
    // URL conversion gives comparable lexical paths on Windows as well as
    // Unix. The renderer still checks canonical paths against the chosen root.
    let root = stylesheet_root
        .ancestors()
        .find(|root| {
            url::Url::from_directory_path(root)
                .ok()
                .and_then(|url| url.to_file_path().ok())
                .is_some_and(|lexical| {
                    relative_assets
                        .iter()
                        .all(|asset| asset.path.starts_with(&lexical))
                })
        })
        .ok_or("project and referenced assets must share a local print root")?;
    if root.parent().is_none() && root != stylesheet_root {
        return Err("project and referenced assets must share a local print directory".into());
    }
    Ok(root.to_owned())
}

fn print_options_for_paths(
    spec: &Value,
    theme: Option<String>,
    paths: Vec<PathBuf>,
    root: &Path,
) -> Result<(Options, Vec<Stylesheet>)> {
    let stylesheets = paths
        .into_iter()
        .map(|actual| {
            let logical = actual.strip_prefix(root)?;
            Ok(Stylesheet {
                css: fs::read_to_string(&actual)?,
                path: print_path(logical)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((
        Options {
            theme,
            variables: mapping(spec, "vars")?,
            page: mapping(spec, "page")?,
            screen: false,
        },
        stylesheets,
    ))
}

pub(crate) fn print_job(
    publication: &Publication,
    stylesheets: Vec<Stylesheet>,
    root: &Path,
) -> Result<PrintInput> {
    let relative = publication.input.asset_base.strip_prefix(root)?;
    let document_path = relative.join("book.html");
    Ok(PrintInput {
        html: publication.print_html_under(root)?,
        document_path: print_path(&document_path)?,
        stylesheets,
        asset_root: root.to_owned(),
        settings: PrintSettings::default(),
    })
}

fn warnings(publication: &Publication) {
    for warning in &publication.warnings {
        eprintln!("  ⚠ {warning}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, io};

    thread_local! {
        static CAPTURE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn record(job: &PrintInput) -> io::Result<()> {
        CAPTURE.with_borrow(|destination| {
            let Some(destination) = destination else {
                return Ok(());
            };
            let mut manifest = String::new();
            for (index, sheet) in job.stylesheets.iter().enumerate() {
                fs::write(destination.join(format!("sheet-{index}.css")), &sheet.css)?;
                manifest.push_str(&format!("{}\n", sheet.path));
            }
            fs::write(destination.join("stylesheets.txt"), manifest)?;
            fs::write(destination.join("document.html"), &job.html)?;
            fs::write(destination.join("document-path.txt"), &job.document_path)?;
            fs::write(
                destination.join("asset-root.txt"),
                job.asset_root.as_os_str().as_encoded_bytes(),
            )?;
            let page = job.settings.page;
            fs::write(
                destination.join("settings.txt"),
                format!(
                    "{}\n{}\n{}\n{}\n{}\n{}\n{}",
                    page.width,
                    page.height,
                    page.margins[0],
                    page.margins[1],
                    page.margins[2],
                    page.margins[3],
                    job.settings.fallback_fonts.join("\n")
                ),
            )?;
            Ok(())
        })
    }

    #[test]
    fn print_preserves_the_base_of_a_sibling_stylesheet() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let project = scratch.path().join("project");
        let shared = scratch.path().join("shared");
        fs::create_dir(&project)?;
        fs::create_dir(&shared)?;
        fs::write(
            project.join("chapter.md"),
            "# Shared stylesheet\n\nProbe text.\n",
        )?;
        let manifest = project.join("scriptorium.yaml");
        fs::write(&manifest, "files: [chapter.md]\ncss: ../shared/print.css\n")?;
        fs::write(
            shared.join("print.css"),
            "p { background-image: url(mark.svg); }",
        )?;
        fs::write(
            shared.join("mark.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="red"/></svg>"#,
        )?;
        let output = project.join("probe.pdf");
        let render_fixture = || {
            render(
                Input::load(&manifest)?,
                Request {
                    report: None,
                    source: manifest.clone(),
                    project: true,
                    output: Some(output.clone()),
                    theme: None,
                    only: Vec::new(),
                    html: false,
                    format: None,
                    execution: None,
                },
            )
        };
        render_fixture()?;
        assert!(fs::read(&output)?.starts_with(b"%PDF-"));
        fs::rename(shared.join("mark.svg"), project.join("mark.svg"))?;
        let missing = render_fixture().expect_err("must not use the project copy");
        assert!(missing.to_string().contains("shared/print.css"));
        assert!(missing.to_string().contains("mark.svg"));
        Ok(())
    }

    #[test]
    fn print_stylesheets_are_separate_and_replayable() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = std::env::var_os("SCRIPTORIUM_TEST_PRINT_CAPTURE")
            .map(PathBuf::from)
            .unwrap_or_else(|| scratch.path().to_owned());
        let project = root.join("project");
        fs::create_dir_all(project.join("styles/art"))?;
        fs::create_dir_all(project.join("styles/fonts"))?;
        fs::create_dir_all(project.join("art"))?;
        fs::create_dir_all(project.join("fonts"))?;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/html-book/img");
        fs::copy(
            fixtures.join("faro.png"),
            project.join("styles/art/mark.png"),
        )?;
        fs::copy(fixtures.join("tormenta.png"), project.join("art/mark.png"))?;
        let archive = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scriptorium-core/resources/themes.tar.gz");
        for (root, name) in [
            ("styles/fonts", "jbmono-400.woff2"),
            ("fonts", "serif-400.woff2"),
        ] {
            let bytes = std::process::Command::new("tar")
                .arg("xOzf")
                .arg(&archive)
                .arg(format!("./base/assets/fonts/{name}"))
                .output()?;
            assert!(bytes.status.success());
            fs::write(project.join(root).join("test.woff2"), bytes.stdout)?;
        }
        fs::write(
            project.join("book.md"),
            "# Stylesheet replay\n\nCascade probe\n\n<div class=\"mark\">Image and font</div>\n",
        )?;
        fs::write(
            project.join("book.yaml"),
            "files: [book.md]\ncss: [styles/base.css, styles/print.css]\n",
        )?;
        let base = ".mark { color: red; width: 120px; height: 28px; }";
        let print = "@font-face { font-family: Fixture; src: url(fonts/test.woff2); }\n.mark { color: blue; background: url(art/mark.png); font-family: Fixture; }";
        fs::write(project.join("styles/base.css"), base)?;
        fs::write(project.join("styles/print.css"), print)?;
        let capture = root.join("capture");
        fs::create_dir_all(&capture)?;
        CAPTURE.set(Some(capture.clone()));
        let print_path = root.join("cli.pdf");
        let result = render(
            Input::load(project.join("book.yaml"))?,
            Request {
                report: None,
                source: project.join("book.yaml"),
                project: true,
                output: Some(print_path.clone()),
                theme: None,
                only: Vec::new(),
                html: false,
                format: None,
                execution: None,
            },
        );
        CAPTURE.set(None);
        result?;
        assert_eq!(
            fs::read_to_string(capture.join("stylesheets.txt"))?,
            "styles/base.css\nstyles/print.css\n"
        );
        assert_eq!(fs::read_to_string(capture.join("sheet-0.css"))?, base);
        assert_eq!(fs::read_to_string(capture.join("sheet-1.css"))?, print);
        assert!(!fs::read_to_string(capture.join("document.html"))?.contains("url(art/mark.png)"));
        assert!(fs::read(print_path)?.starts_with(b"%PDF-"));
        Ok(())
    }
}
