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
