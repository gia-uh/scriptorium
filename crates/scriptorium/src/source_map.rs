//! Optional machine-readable render results. Offsets refer to loaded bytes.
use scriptorium_core::{Input, Publication, Result};
use serde_json::{Value, json};
use std::path::{Component, Path};

pub struct Report {
    sources: Vec<Value>,
    outputs: Vec<Value>,
    diagnostics: Vec<Value>,
    input: Option<String>,
    next_id: usize,
}

impl Report {
    pub fn new() -> Self {
        Self {
            sources: vec![],
            outputs: vec![],
            diagnostics: vec![],
            input: None,
            next_id: 0,
        }
    }

    pub fn identify(&mut self, input: &Input) -> Result<()> {
        self.input = input.sha256.clone();
        for source in &input.sources {
            let path = source
                .path
                .strip_prefix(&input.asset_base)
                .or_else(|_| source.path.strip_prefix(input.path.parent().unwrap()))?;
            let mut parts = Vec::new();
            for component in path.components() {
                match component {
                    Component::Normal(value) => {
                        parts.push(value.to_str().ok_or("non-UTF-8 source path")?)
                    }
                    Component::CurDir => (),
                    _ => {
                        return Err(
                            "mapped sources must be relative to the project directory".into()
                        );
                    }
                }
            }
            self.sources.push(json!({"path":parts.join("/"),"occurrence":source.occurrence,"sha256":source.sha256}));
        }
        Ok(())
    }

    pub fn edition(
        &mut self,
        publication: &mut Publication,
        name: &str,
        format: &str,
    ) -> Result<()> {
        let mut blocks = Vec::new();
        for block in &mut publication.blocks {
            if block.html.trim().is_empty() {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            if format != "pdf" {
                block.assign_output_id(id)?;
            }
            let source =
                block
                    .origin
                    .as_ref()
                    .zip(block.source_range.as_ref())
                    .map(|(origin, range)| {
                        let mut source = self.sources[origin.occurrence].clone();
                        source["start"] = json!(range.start);
                        source["end"] = json!(range.end);
                        source
                    });
            blocks.push(json!({"id":id, "generated":source.is_none(), "source":source}));
        }
        let cells = &publication.freeze;
        let count = publication.code.iter().filter(|code| code.run).count();
        if count != cells.len()
            || publication
                .input
                .freeze_policy
                .as_ref()
                .is_some_and(|policy| policy["cells"].as_array().map(Vec::len) != Some(count))
        {
            self.diagnostics.push(json!({"code":"freeze_count_mismatch","severity":"error","output":name,"message":"The executable blocks and freeze records differ."}));
        }
        for cell in cells {
            let code = cell["status"].as_str().unwrap_or("unknown");
            if code != "verified" {
                let severity = if code == "source_only" {
                    "info"
                } else {
                    "error"
                };
                self.diagnostics.push(json!({"code":code,"severity":severity,"output":name,"cell":cell["fingerprint"]["identity"],"message":format!("The execution record has status {code}.")}));
            }
        }
        for warning in &publication.warnings {
            self.diagnostic("warning", Some(name), warning);
        }
        self.outputs
            .push(json!({"name":name, "format":format, "blocks":blocks, "freeze":cells}));
        Ok(())
    }

    pub fn diagnostic(&mut self, severity: &str, name: Option<&str>, message: &str) {
        let cosmetic = severity == "warning"
            && matches!(
                message,
                "Error while parsing declaration \"-webkit-print-color-adjust:exact;\": unknown property -webkit-print-color-adjust"
                    | "Error while parsing declaration \"print-color-adjust:exact;\": unknown property print-color-adjust"
                    | "Error while parsing declaration \"display:flow-root;\": Basic(UnexpectedToken)"
                    | "Error while parsing declaration \"display:flow-root\": Basic(UnexpectedToken)"
            );
        let severity = if cosmetic { "info" } else { severity };
        let code = if cosmetic {
            "print_css_fallback"
        } else if message.contains("missing asset ") {
            "missing_asset"
        } else if severity == "error" {
            "render_error"
        } else {
            "render_warning"
        };
        self.diagnostics
            .push(json!({"severity":severity,"code":code,"output":name,"message":message}));
    }

    pub fn write(self, path: &Path, success: bool) -> Result<()> {
        let releasable = success
            && !self.outputs.is_empty()
            && self.diagnostics.iter().all(|d| {
                d["severity"] == "info"
                    && (d["code"] == "source_only" || d["code"] == "print_css_fallback")
            });
        let report = json!({"version":1,"success":success,"releasable":releasable,"input_sha256":self.input,
            "sources":self.sources,"outputs":self.outputs,"diagnostics":self.diagnostics});
        serde_json::to_writer_pretty(std::fs::File::create_new(path)?, &report)?;
        Ok(())
    }
}
