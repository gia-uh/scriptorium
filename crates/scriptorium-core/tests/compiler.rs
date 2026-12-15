use scriptorium_core::{Input, Options, compile};
use std::{fs, path::PathBuf};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ordered")
}

#[test]
fn compiles_ordered_sources_to_a_document() {
    let base = fixture();
    let input = Input::load(base.join("scriptorium.yaml")).unwrap();
    assert_eq!(input.sources.len(), 3);
    assert_eq!(input.sources[1].path, input.sources[2].path);
    let publication = compile(input, &Options::default()).unwrap();
    let html = publication.html().unwrap();
    assert!(html.contains("Shared value") && !html.contains("Discarded chapter metadata"));
    assert!(!html.contains("Ignored comment"));
    assert!(html.contains("<aside class=\"test-panel\"><strong>Test panel</strong>"));
    assert!(html.contains("id=\"methods-2\""));
    assert!(html.contains("href=\"#fig-demo\""));
    assert!(html.contains("id=\"cite-1\""));
    assert!(html.contains("<code>@fig-literal</code>"));
    assert!(html.contains("@fig-literal and a [~literal]"));
    assert_eq!(html.matches("<tbody>").count(), 2);
    assert_eq!(html.matches("<td>").count(), 160);
    assert_eq!(html.matches("class=\"math-display\"").count(), 2);
    assert!(
        html.contains("<svg")
            && html.contains("<path")
            && !html.contains("<code class=\"math-err\"")
    );
    assert!(html.contains("<img src=\"images/x.png\""));
    assert_eq!(publication.assets[0].path, base.join("images/x.png"));
    for occurrence in [1, 2] {
        assert!(publication.blocks.iter().any(|block| {
            block.heading.is_some()
                && block
                    .origin
                    .as_ref()
                    .is_some_and(|origin| origin.occurrence == occurrence && origin.first_line == 1)
        }));
    }
    let standalone = compile(
        Input::load(base.join("chapters/example.md")).unwrap(),
        &Options::default(),
    )
    .unwrap();
    assert_eq!(
        standalone.assets[0].path,
        base.join("chapters/images/x.png")
    );
}

#[test]
fn never_falls_back_to_the_shadow_asset() {
    let base = std::env::temp_dir().join(format!("scriptorium-core-root-{}", std::process::id()));
    fs::create_dir_all(base.join("chapters/images")).unwrap();
    fs::create_dir_all(base.join("images")).unwrap();
    let manifest = base.join("scriptorium.yaml");
    fs::write(&manifest, "files: [chapters/a.md]\n").unwrap();
    let chapter = base.join("chapters/a.md");
    fs::write(&chapter, "![Pixel](images/x.png)\n").unwrap();
    let selected = base.join("images/x.png");
    let shadow = base.join("chapters/images/x.png");
    fs::copy(fixture().join("images/x.png"), &selected).unwrap();
    fs::copy(fixture().join("chapters/images/x.png"), &shadow).unwrap();
    let build = || compile(Input::load(&manifest).unwrap(), &Options::default());
    let first = build().unwrap();
    let html = first.html().unwrap();
    assert!(html.contains("src=\"images/x.png\""));
    let chosen = fs::read(&first.assets[0].path).unwrap();
    assert_ne!(chosen, fs::read(&shadow).unwrap());
    assert_eq!(chosen, fs::read(fixture().join("images/x.png")).unwrap());
    fs::copy(fixture().join("images/x.png"), &shadow).unwrap();
    assert_eq!(fs::read(&build().unwrap().assets[0].path).unwrap(), chosen);
    fs::copy(fixture().join("chapters/images/x.png"), &selected).unwrap();
    assert_ne!(fs::read(&build().unwrap().assets[0].path).unwrap(), chosen);
    fs::remove_file(&selected).unwrap();
    assert!(build().unwrap_err().to_string().contains("missing asset"));
    let standalone = compile(Input::load(&chapter).unwrap(), &Options::default()).unwrap();
    assert_eq!(standalone.assets[0].path, shadow);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn compiles_reference_passes_in_publication_order() {
    let source = fixture().with_file_name("references.md");
    let publication = compile(Input::load(source).unwrap(), &Options::default()).unwrap();
    let html = publication.html().unwrap();
    assert!(
        publication.warnings.is_empty(),
        "{:?}",
        publication.warnings
    );
    assert!(html.contains("fnref-2-1") && html.contains("fnref-3-1"));
    assert!(html.contains("id=\"citeref-1-1\" href=\"#cite-1\">1</a>"));
    assert!(html.contains("id=\"citeref-2-2\" href=\"#cite-2\">2</a>"));
    assert!(
        html.contains("id=\"glossref-alloy-2\"") && html.contains("href=\"#glossref-alloy-2\"")
    );
    assert!(html.contains("id=\"tl-launch\"") && html.contains("2020s"));
    assert!(html.contains("<span style=\"white-space:nowrap\"><em>emphasis</em>,</span>"));
    assert!(html.contains("<span style=\"white-space:nowrap\">32%,</span>"));
    assert_eq!(publication.units().len(), 2);
    assert_eq!(publication.units()[0].id.as_deref(), Some("chap-a"));
    assert_eq!(
        publication.blocks[publication.units()[0].blocks[0]]
            .master
            .as_deref(),
        Some("cover")
    );
    assert_eq!(publication.code[0].source, "print(\"sample\")");
    assert_eq!(publication.code[0].export.as_deref(), Some("sample.py"));
    assert!(publication.code[0].run && publication.code[0].continuation);
    assert!(publication.code[0].origin.is_some());
    let screen = compile(
        Input::load(fixture().with_file_name("references.md")).unwrap(),
        &Options {
            screen: true,
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        screen
            .html()
            .unwrap()
            .contains("href=\"#chap-a\">Chapter 1</a>")
    );
}

#[test]
fn emits_fixed_deck_groups() {
    let source = fixture().with_file_name("deck.md");
    let deck = compile(Input::load(source).unwrap(), &Options::default()).unwrap();
    let html = deck.html().unwrap();
    assert_eq!(html.matches("class=\"slide ").count(), 5);
    assert!(html.contains("class=\"slide section\""));
    assert!(html.contains("class=\"slide statement\""));
    assert!(html.contains("class=\"slide-counter\">4 / 5"));
}
