use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(root: &Path, args: &[&str], status: i32) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_scriptorium"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(status),
        "{args:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn editions_share_project_checkpoint_bytes() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    fs::create_dir(root.join("chapters")).unwrap();
    fs::write(
        root.join("chapters/-First 'round$.md"),
        r#"# First

~~~python {export=court.py}
print("{{piece}}")
~~~

::: checkpoint serve
Ready to serve.
:::
"#,
    )
    .unwrap();
    fs::write(
        root.join("chapters/Second.md"),
        r#"# Second

~~~python {export=bench.py}
print("second")
~~~

::: checkpoint serve
:::
"#,
    )
    .unwrap();
    let manifest = "Book 'plan$.yaml";
    fs::write(
        root.join(manifest),
        r#"
vars: {piece: paddle, title: A book}
files: ["chapters/-First 'round$.md", chapters/Second.md]
timeline: []
timeline-group: year
outputs:
  examples: {format: tangle, checkpoints: true}
  print: {format: pdf}
  reader: {format: html, vars: {piece: decoy}}
  docs: {format: docs, repo-url: 'https://github.com/example/project/tree/main/docs', edit-path: 'manual', version: '1'}
"#,
    )
    .unwrap();
    let built = cli(root, &["build", manifest, "--no-execute"], 0);
    assert!(String::from_utf8_lossy(&built.stdout).contains(", version 1"));
    assert!(
        fs::read(root.join("print.pdf"))
            .unwrap()
            .starts_with(b"%PDF-")
    );
    let first = fs::read(root.join("examples/-First 'round$/serve/court.py")).unwrap();
    assert_eq!(first, b"print(\"paddle\")\n");
    for edition in ["docs", "reader"] {
        assert_eq!(
            fs::read(root.join(edition).join("downloads/0/court.py")).unwrap(),
            first
        );
        assert_eq!(
            fs::read(root.join(edition).join("downloads/1/bench.py")).unwrap(),
            b"print(\"second\")\n"
        );
    }
    let docs = fs::read_to_string(root.join("docs/first.html")).unwrap();
    assert!(docs.contains("data-github=\"example/project\""));
    assert!(docs.contains("/example/project/edit/HEAD/manual/chapters/-First%20&#x27;round$.md"));
    let chapter = fs::read_to_string(root.join("reader/chapters/001.html")).unwrap();
    assert!(chapter.contains("downloads/0/court.py"));
    assert!(!chapter.contains("downloads/1/bench.py"));
    assert!(chapter.contains("scriptorium tangle --checkpoint='-First "));
    let worker = fs::read_to_string(root.join("reader/sw.js")).unwrap();
    assert!(worker.contains("downloads/0/court.py"));
    assert!(worker.contains("downloads/1/bench.py"));
    let command = cli(
        root,
        &[
            "tangle",
            "--checkpoint=-First 'round$/serve",
            "-d",
            "selected",
            "--",
            manifest,
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&command.stdout).contains("court.py"));
    assert_eq!(fs::read(root.join("selected/court.py")).unwrap(), first);
}

#[test]
fn filters_and_formats_resolve_paths_before_rendering() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    fs::create_dir(root.join("project")).unwrap();
    fs::write(root.join("project/chapter.md"), "# Document\n\nBody").unwrap();
    let project = "project/book.yaml";
    fs::write(
        root.join(project),
        "files: [chapter.md]\noutputs:\n  web: {format: docs}\n  print: {format: pdf}\n",
    )
    .unwrap();
    cli(root, &["render", project, "--output=ambiguous"], 2);
    assert!(!root.join("ambiguous").exists());
    cli(root, &["render", project, "--only", "unknown"], 2);
    assert!(!root.join("project/web").exists());
    cli(
        root,
        &[
            "render", project, "--only", "web", "--only", "web", "-o", "docs",
        ],
        0,
    );
    assert!(root.join("docs/document.html").is_file());
    assert!(!root.join("project/print.pdf").exists());
    cli(
        root,
        &[
            "render",
            project,
            "--html",
            "--format=docs",
            "--only",
            "unknown",
        ],
        0,
    );
    assert!(root.join("project/book.html").is_file());
    cli(
        root,
        &["render", "project/chapter.md", "--format", "html"],
        0,
    );
    assert!(root.join("project/chapter/sw.js").is_file());
}

#[test]
fn docs_index_uses_first_project_file_for_edit_link_and_date() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(root)
                .env("GIT_AUTHOR_DATE", "2024-06-07T12:00:00Z")
                .env("GIT_COMMITTER_DATE", "2024-06-07T12:00:00Z")
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    fs::write(root.join("first.md"), "# First\n\nFirst body.").unwrap();
    fs::write(root.join("second.md"), "# Second\n\nSecond body.").unwrap();
    git(&["init", "-q"]);
    git(&["add", "first.md"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "Add first chapter",
    ]);

    for (files, repo, edit, prefix) in [
        ("first.md", "github.com", "edit", "/guide/"),
        ("first.md, second.md", "gitlab.com", "-/edit", "manual/"),
    ] {
        if repo == "gitlab.com" {
            fs::write(root.join("first.md"), "Preamble.\n\n# First\n\nFirst body.").unwrap();
        }
        fs::write(
            root.join("project.yaml"),
            format!(
                "files: [{files}]\noutputs:\n  site: {{format: docs, repo-url: 'https://{repo}/example/project', edit-path: '{prefix}'}}\n"
            ),
        )
        .unwrap();
        cli(
            root,
            &["render", "project.yaml", "--only", "site", "--no-execute"],
            0,
        );
        let link = format!(
            "https://{repo}/example/project/{edit}/HEAD/{}",
            prefix.trim_start_matches('/')
        );
        for page in ["index", "first"] {
            let html = fs::read_to_string(root.join(format!("site/{page}.html"))).unwrap();
            assert!(html.contains(&format!("{link}first.md")));
            assert!(html.contains("Last updated 2024-06-07"));
            assert_eq!(
                html.contains("Preamble."),
                page == "index" && repo == "gitlab.com"
            );
        }
        if repo == "gitlab.com" {
            let html = fs::read_to_string(root.join("site/second.html")).unwrap();
            assert!(html.contains(&format!("{link}second.md")));
            assert!(!html.contains("Last updated 2024-06-07"));
        }
    }

    fs::write(
        root.join("project.yaml"),
        "files: [first.md]\noutputs:\n  plain: {format: docs}\n",
    )
    .unwrap();
    cli(root, &["render", "project.yaml", "--no-execute"], 0);
    let html = fs::read_to_string(root.join("plain/index.html")).unwrap();
    assert!(!html.contains("Edit this page"));
    assert!(html.contains("Last updated 2024-06-07"));
}

#[test]
fn unsupported_timeline_metadata_warns_without_losing_inline_events() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    fs::write(
        root.join("first.md"),
        "# First\n\n[>2022: Beta] and [>2021: Alpha].\n\n::: timeline\n:::\n",
    )
    .unwrap();
    let mapping = "third: {date: 2023, label: Gamma, unmarked: true}";
    fs::write(root.join("events.yaml"), mapping).unwrap();
    let warning = "`timeline:` is neither a mapping nor a path to one";
    for (edition, metadata, warns, gamma) in [
        ("scalar", "timeline: 42".to_owned(), true, false),
        ("list", "timeline: [unexpected]".to_owned(), true, false),
        ("bool", "timeline: true".to_owned(), true, false),
        ("absent", String::new(), false, false),
        ("empty", "timeline: {}".to_owned(), false, false),
        ("mapping", format!("timeline: {{{mapping}}}"), false, true),
        ("path", "timeline: events.yaml".to_owned(), false, true),
    ] {
        fs::write(
            root.join("project.yaml"),
            format!("files: [first.md]\n{metadata}\noutputs:\n  {edition}: {{format: docs}}\n"),
        )
        .unwrap();
        let output = cli(root, &["render", "project.yaml", "--no-execute"], 0);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains(warning),
            warns
        );
        let route = root.join(edition);
        assert!(route.join("index.html").is_file());
        assert!(route.join("404.html").is_file());
        let html = fs::read_to_string(route.join("first.html")).unwrap();
        assert!(html.contains("<strong>2021</strong>"));
        assert!(html.contains("<strong>2022</strong>"));
        assert_eq!(html.contains("Gamma"), gamma);
    }

    fs::write(
        root.join("first.md"),
        "::: timeline\n:::\n\n::: timeline\n:::\n",
    )
    .unwrap();
    fs::write(
        root.join("project.yaml"),
        "files: [first.md]\ntimeline: 42\noutputs:\n  invalid: {format: docs}\n",
    )
    .unwrap();
    let output = cli(root, &["render", "project.yaml", "--no-execute"], 2);
    assert!(String::from_utf8_lossy(&output.stderr).contains("multiple timeline placeholders"));
    assert!(!root.join("invalid").exists());
}

#[test]
fn revision_editions_share_cell_output_without_running_the_interpreter_again() {
    use scriptorium_core::{
        Execution, Input, Options, compile_recording_execution, compile_replaying_execution,
    };
    use std::{collections::BTreeMap, fs};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("note.md");
    let count = directory.path().join("executions");
    fs::write(
        &source,
        r#"# Local preview

```python {run echo=false}
from pathlib import Path
with Path("executions").open("a") as log:
    log.write("ran\n")
print(Path("ambient.txt").read_text())
```
"#,
    )
    .unwrap();
    fs::write(directory.path().join("ambient.txt"), "Recorded result").unwrap();
    let input = Input::load(&source).unwrap();
    let marks = BTreeMap::new();
    let (screen, recording) =
        compile_recording_execution(input.clone(), &Options::default(), Execution::Run, &marks)
            .unwrap();
    assert!(screen.html().unwrap().contains("Recorded result"));

    fs::write(directory.path().join("ambient.txt"), "Changed result").unwrap();
    fs::remove_dir_all(directory.path().join(".scriptorium")).unwrap();
    let print = compile_replaying_execution(input.clone(), &Options::default(), &recording, &marks)
        .unwrap();
    let html = print.print_html().unwrap();
    assert!(html.contains("Recorded result"));
    assert!(!html.contains("Changed result"));
    assert!(fs::read_to_string(&count).unwrap().lines().eq(["ran"]));
    assert!(!directory.path().join(".scriptorium").exists());

    let mut changed = input;
    changed.markdown = changed.markdown.replace("ambient.txt", "different.txt");
    let rejected = compile_replaying_execution(changed, &Options::default(), &recording, &marks);
    assert!(rejected.unwrap_err().to_string().contains("differs"));
    assert!(fs::read_to_string(&count).unwrap().lines().eq(["ran"]));
}

#[test]
fn project_print_warns_for_missing_images_without_using_the_chapter_shadow() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let project = root.join("project");
    fs::create_dir_all(project.join("chapters")).unwrap();
    fs::write(project.join("book.yaml"), "files: [chapters/a.md]\n").unwrap();
    fs::write(
        project.join("chapters/a.md"),
        "# First\n\nBefore ![Image & label](drawing.svg) after.\n",
    )
    .unwrap();
    fs::write(project.join("chapters/drawing.svg"), "shadow").unwrap();

    let args = ["render", "project/book.yaml", "-o", "result.pdf"];
    let result = cli(root, &args, 0);
    let diagnostics = String::from_utf8_lossy(&result.stderr);
    assert!(diagnostics.contains("a.md:3: missing asset \"drawing.svg\""));
    assert!(
        fs::read(root.join("result.pdf"))
            .unwrap()
            .starts_with(b"%PDF-")
    );

    fs::write(
        project.join("drawing.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50"><rect width="50" height="50" fill="red"/></svg>"#,
    )
    .unwrap();
    let result = cli(root, &args, 0);
    assert!(!String::from_utf8_lossy(&result.stderr).contains("missing asset"));

    fs::remove_file(project.join("drawing.svg")).unwrap();
    fs::write(
        project.join("book.yaml"),
        "files: [chapters/a.md]\nassets: [drawing.svg]\n",
    )
    .unwrap();
    let result = cli(root, &args, 2);
    assert!(String::from_utf8_lossy(&result.stderr).contains("missing asset \"drawing.svg\""));
}

#[test]
fn print_keeps_the_base_of_explicit_sibling_assets() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    fs::create_dir(root.join("project")).unwrap();
    fs::create_dir(root.join("assets")).unwrap();
    fs::write(
        root.join("project/book.yaml"),
        "files: [chapter.md]\ncss: print.css\n",
    )
    .unwrap();
    fs::write(
        root.join("project/chapter.md"),
        "# Chapter\n\n![Mark](../assets/mark.svg)\n",
    )
    .unwrap();
    fs::write(
        root.join("project/print.css"),
        "p { background-image: url(../assets/style.svg); }",
    )
    .unwrap();
    let image = r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="50"><rect width="50" height="50" fill="red"/></svg>"#;
    fs::write(root.join("assets/mark.svg"), image).unwrap();
    fs::write(root.join("assets/style.svg"), image).unwrap();

    let args = ["render", "project/book.yaml", "-o", "result.pdf"];
    cli(root, &args, 0);
    assert!(
        fs::read(root.join("result.pdf"))
            .unwrap()
            .starts_with(b"%PDF-")
    );

    fs::remove_file(root.join("assets/style.svg")).unwrap();
    let missing = cli(root, &args, 2);
    let diagnostics = String::from_utf8_lossy(&missing.stderr);
    assert!(diagnostics.contains("project/print.css"), "{diagnostics}");
    assert!(diagnostics.contains("../assets/style.svg"), "{diagnostics}");
}
