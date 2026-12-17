use super::{files::Grant, frame, snapshot::Snapshot};
use scriptorium_core::{Publication, Result};
use scriptorium_pdf::PrintInput;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use url::Url;

#[derive(Clone, Copy)]
enum Kind {
    Asset,
    Stylesheet,
}

pub(super) struct Stage<'a> {
    snapshot: &'a Snapshot,
    destination: PathBuf,
    seen: BTreeSet<PathBuf>,
}

impl<'a> Stage<'a> {
    pub fn new(snapshot: &'a Snapshot) -> Result<Self> {
        let destination = snapshot.print_root();
        fs::create_dir(&destination)?;
        Ok(Self {
            snapshot,
            destination,
            seen: BTreeSet::new(),
        })
    }

    pub fn prepare(&mut self, job: &mut PrintInput, publication: &Publication) -> Result<()> {
        for asset in &publication.assets {
            self.add(&asset.path, Kind::Asset)?;
        }
        let captured = RefCell::new(Vec::new());
        frame::clean(
            &job.html,
            None,
            |url| {
                captured.borrow_mut().push((Kind::Asset, url.to_owned()));
                None
            },
            |url| {
                captured
                    .borrow_mut()
                    .push((Kind::Stylesheet, url.to_owned()));
                None
            },
        );
        let base = publication.input.asset_base.clone();
        self.references(&base, captured.into_inner())?;
        for stylesheet in &job.stylesheets {
            let path = self.snapshot.working().join(&stylesheet.path);
            self.scan_css(
                path.parent().ok_or("stylesheet has no base")?,
                &stylesheet.css,
            )?;
        }
        job.asset_root = self.destination.clone();
        Ok(())
    }

    fn references(&mut self, base: &Path, references: Vec<(Kind, String)>) -> Result<()> {
        for (kind, url) in references {
            if let Some(path) = self.path(base, &url)? {
                self.add(&path, kind)?;
            }
        }
        Ok(())
    }

    fn scan_css(&mut self, base: &Path, css: &str) -> Result<()> {
        let captured = RefCell::new(Vec::new());
        frame::clean_css(
            css,
            &mut |url| {
                captured.borrow_mut().push((Kind::Asset, url.to_owned()));
                None
            },
            &mut |url| {
                captured
                    .borrow_mut()
                    .push((Kind::Stylesheet, url.to_owned()));
                None
            },
        );
        self.references(base, captured.into_inner())
    }

    fn path(&self, base: &Path, reference: &str) -> Result<Option<PathBuf>> {
        if reference.is_empty() || reference.starts_with('#') || reference.starts_with("data:") {
            return Ok(None);
        }
        let base = Url::from_directory_path(base).map_err(|_| "invalid staged resource base")?;
        let url = base.join(reference)?;
        let path = url
            .to_file_path()
            .map_err(|_| format!("denied print resource {reference:?}"))?;
        let path = if reference.starts_with('/') && !reference.starts_with("//") {
            self.snapshot.working().join(path.strip_prefix("/")?)
        } else {
            path
        };
        if reference.starts_with("file:") && !self.snapshot.asset_explicit(&path) {
            return Err(format!("unlisted print file URL {reference:?}").into());
        }
        Ok(Some(path))
    }

    fn add(&mut self, path: &Path, kind: Kind) -> Result<()> {
        let relative = path
            .strip_prefix(self.snapshot.working())
            .map_err(|_| "print resource is outside the revision volume")?;
        if !self.snapshot.asset_allowed(path) {
            return Err(format!("print resource was not captured: {}", relative.display()).into());
        }
        if !self.seen.insert(relative.to_owned()) {
            return Ok(());
        }
        let destination = self.destination.join(relative);
        fs::create_dir_all(destination.parent().ok_or("print resource has no parent")?)?;
        let grant = Grant::Root {
            root: self.snapshot.working(),
            relative,
        };
        if let Err(error) = grant.read(Some(&destination)) {
            self.seen.remove(relative);
            let _ = fs::remove_file(&destination);
            return Err(format!("print resource {}: {error}", relative.display()).into());
        }
        if matches!(kind, Kind::Stylesheet) {
            let css = fs::read_to_string(&destination)?;
            self.scan_css(path.parent().ok_or("stylesheet has no base")?, &css)?;
        }
        Ok(())
    }
}
