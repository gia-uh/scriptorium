use super::{
    compiled::Compiled,
    http, identity,
    launch::{self, Launch},
    schedule::{Book, Schedule},
    snapshot,
    watch::{CoverageFault, Observation, Watch},
};
use scriptorium_core::{Execution, Result};
use scriptorium_pdf::PrintInput;
use serde_json::json;
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tiny_http::{Method, Request, Server};

type Bytes = Arc<[u8]>;
type Rendered = std::result::Result<Bytes, String>;

const CONFLICT: &str = "Source changed. Click Export PDF again when the new revision is ready.";

enum Finished {
    Compile(u64, Box<Result<Compiled>>),
    Book(Book, Rendered, u128),
    Chapter(Book, usize, Rendered, u128),
}

struct Coordinator {
    source: PathBuf,
    execution: Option<Execution>,
    launch: Launch,
    watch: Option<Arc<Watch>>,
    schedule: Schedule<Request>,
    started: Instant,
    next_scan: Instant,
    retry_watch: Option<Instant>,
    recovering: bool,
    observed_at: u128,
    last_scan_ms: u128,
    inbox: mpsc::Receiver<Finished>,
    workers: mpsc::Sender<Finished>,
    display: Option<(u64, Arc<Compiled>)>,
    phase: &'static str,
    error: Option<String>,
    selected: Option<String>,
    unit: usize,
    books: BTreeMap<String, Rendered>,
    last_book: Option<(Book, Bytes)>,
    last_book_ms: Option<(Book, u128)>,
    last_chapter_ms: Option<(Book, usize, u128)>,
    chapters: BTreeMap<(String, usize), Rendered>,
    chapter_active: bool,
    identity_sequence: u64,
    cancellation: Arc<AtomicBool>,
    compilation: Option<JoinHandle<()>>,
}

pub(super) fn run(source: PathBuf, port: u16, execution: Option<Execution>) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let host = listener.local_addr()?.to_string();
    let origin = format!("http://{host}");
    let server = Server::from_listener(listener, None).map_err(|error| error.to_string())?;
    launch::install_interrupt()?;
    let launch = Launch::new(
        source.parent().ok_or("preview source has no parent")?,
        &host,
    )?;
    let (workers, inbox) = mpsc::channel();
    let started = Instant::now();
    let mut coordinator = Coordinator {
        source,
        execution,
        launch,
        watch: None,
        schedule: Schedule::new(),
        started,
        next_scan: started + Duration::from_secs(2),
        retry_watch: None,
        recovering: false,
        observed_at: epoch_ms(),
        last_scan_ms: 0,
        inbox,
        workers,
        display: None,
        phase: "Building",
        error: None,
        selected: None,
        unit: 0,
        books: BTreeMap::new(),
        last_book: None,
        last_book_ms: None,
        last_chapter_ms: None,
        chapters: BTreeMap::new(),
        chapter_active: false,
        identity_sequence: 0,
        cancellation: Arc::new(AtomicBool::new(false)),
        compilation: None,
    };
    coordinator.register();

    while !launch::interrupted() {
        coordinator.tick();
        if let Some(request) = server.recv_timeout(Duration::from_millis(20))? {
            if !http::allowed(&request, &host, &origin, coordinator.launch.capability()) {
                http::text(request, 403, "Forbidden");
            } else {
                coordinator.request(request);
            }
        }
    }
    coordinator.cancellation.store(true, Ordering::Relaxed);
    if let Some(compilation) = coordinator.compilation.take() {
        let _ = compilation.join();
    }
    Ok(())
}

impl Coordinator {
    fn invalidate(&mut self, now: Instant) {
        for waiter in self.schedule.observe(now) {
            http::text(waiter, 409, CONFLICT);
        }
        self.observed_at = epoch_ms();
        if !self.recovering {
            self.phase = "Building";
            self.error = None;
        }
        self.books.clear();
        self.chapters.clear();
    }

    fn fault(&mut self, message: String) {
        let now = Instant::now();
        if !self.recovering {
            self.invalidate(now);
            self.recovering = true;
        }
        // A disconnected watcher cannot report useful observations. Keeping it
        // active would let each failed read postpone registration again.
        self.watch = None;
        self.retry_watch = Some(now + Duration::from_secs(1));
        self.phase = "Rescanning";
        if self.error.as_deref() != Some(&message) {
            eprintln!("{message}");
        }
        self.error = Some(message);
    }

    fn observe(&mut self) {
        let Some(watch) = &self.watch else { return };
        match watch.drain() {
            Ok(observations) => {
                for observation in observations {
                    match observation {
                        Observation::Change if self.retry_watch.is_none() => {
                            self.invalidate(Instant::now())
                        }
                        Observation::Change => {}
                        Observation::CoverageLost(reason) => self.fault(reason.into()),
                    }
                }
            }
            Err(error) => self.fault(format!("Filesystem watch failed: {error}")),
        }
    }

    fn current(&self) -> Option<&Arc<Compiled>> {
        self.display.as_ref().and_then(|(revision, data)| {
            (*revision == self.schedule.revision()
                && !self.recovering
                && self.retry_watch.is_none())
            .then_some(data)
        })
    }

    fn check(&mut self, revision: u64, data: &Compiled) -> bool {
        let original = self.source.parent().unwrap();
        let started = Instant::now();
        let verified = data.verify(original);
        self.last_scan_ms = started.elapsed().as_millis();
        self.observe();
        match &verified {
            Ok(false) if revision == self.schedule.revision() => self.invalidate(Instant::now()),
            Err(error) if revision == self.schedule.revision() => {
                self.fault(format!("Input verification failed: {error}"))
            }
            _ => {}
        }
        matches!(verified, Ok(true))
            && revision == self.schedule.revision()
            && self.retry_watch.is_none()
    }

    fn register(&mut self) {
        match Watch::new().and_then(|watch| {
            snapshot::watch_source(&watch, &self.source)?;
            Ok(watch)
        }) {
            Ok(watch) => {
                self.watch = Some(Arc::new(watch));
                self.retry_watch = None;
            }
            Err(error) => self.fault(error.to_string()),
        }
    }

    fn tick(&mut self) {
        self.observe();
        let now = Instant::now();
        if self.retry_watch.is_some_and(|retry| now >= retry) {
            self.register();
        }
        if now >= self.next_scan {
            self.next_scan = now + Duration::from_secs(2);
            if let Some(data) = self.current().cloned() {
                self.check(self.schedule.revision(), &data);
            }
        }
        while let Ok(finished) = self.inbox.try_recv() {
            self.finished(finished);
        }
        if self.retry_watch.is_some() {
            return;
        }
        if let Some(revision) = self.schedule.start_compile(now) {
            let tx = self.workers.clone();
            let source = self.source.clone();
            let directory = self.launch.directory().to_owned();
            let execution = self.execution;
            let watch = self.watch.as_ref().expect("registered watcher").clone();
            let cancellation = self.cancellation.clone();
            self.compilation = Some(std::thread::spawn(move || {
                let compiled =
                    Compiled::build(&source, &directory, execution, &watch, cancellation);
                let _ = tx.send(Finished::Compile(revision, Box::new(compiled)));
            }));
        }
        let idle = self
            .selected
            .as_ref()
            .filter(|edition| !self.books.contains_key(*edition))
            .map(|edition| Book {
                revision: self.schedule.revision(),
                edition: edition.clone(),
            });
        if let Some(book) = self.schedule.start_book(now, self.started, idle) {
            let data = self
                .current()
                .expect("book requires a current compilation")
                .clone();
            let job = data
                .editions
                .iter()
                .find(|edition| edition.name == book.edition)
                .ok_or("Unknown edition")
                .and_then(|edition| edition.book())
                .map_err(str::to_owned);
            let tx = self.workers.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                let result = job.and_then(render);
                let _ = tx.send(Finished::Book(book, result, started.elapsed().as_millis()));
                drop(data);
            });
        }
        self.start_chapter();
    }

    fn start_chapter(&mut self) {
        if self.chapter_active {
            return;
        }
        let Some(data) = self.current().cloned() else {
            return;
        };
        let Some(edition) = data
            .editions
            .iter()
            .find(|edition| Some(&edition.name) == self.selected.as_ref())
        else {
            return;
        };
        let unit = self.unit;
        if self.chapters.contains_key(&(edition.name.clone(), unit)) {
            return;
        }
        let book = Book {
            revision: self.schedule.revision(),
            edition: edition.name.clone(),
        };
        let tx = self.workers.clone();
        self.chapter_active = true;
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = data
                .editions
                .iter()
                .find(|edition| edition.name == book.edition)
                .expect("selected edition belongs to captured compilation")
                .chapter(unit)
                .and_then(render);
            let _ = tx.send(Finished::Chapter(
                book,
                unit,
                result,
                started.elapsed().as_millis(),
            ));
        });
    }

    fn finished(&mut self, event: Finished) {
        match event {
            Finished::Compile(revision, result) => {
                let result = *result;
                if let Some(compilation) = self.compilation.take() {
                    let _ = compilation.join();
                }
                self.observe();
                if let Ok(data) = &result {
                    if revision == self.schedule.revision() {
                        self.check(revision, data);
                    }
                } else if let Err(error) = &result
                    && revision == self.schedule.revision()
                {
                    if error.is::<CoverageFault>() {
                        self.fault(error.to_string());
                    } else if error.is::<snapshot::CaptureChanged>() {
                        self.invalidate(Instant::now());
                    }
                }
                let exportable = result.as_ref().is_ok_and(|data| !data.editions.is_empty());
                if self.retry_watch.is_some() {
                    self.schedule.discard_compile(revision);
                    return;
                }
                if !self.schedule.finish_compile(revision, exportable) {
                    return;
                }
                self.recovering = false;
                match result {
                    Ok(mut data) => {
                        let previous = self.display.as_ref().map(|(_, data)| data.as_ref());
                        data.stabilize(previous, &mut self.identity_sequence);
                        self.unit = previous
                            .and_then(|previous| {
                                let old_selected = previous.units.get(self.unit)?;
                                data.unit_index(old_selected.id).or_else(|| {
                                    let survivors = previous.units.iter().enumerate().filter_map(
                                        |(index, unit)| data.unit_index(unit.id).map(|_| index),
                                    );
                                    let neighbor = identity::nearest(self.unit, survivors)?;
                                    data.unit_index(previous.units[neighbor].id)
                                })
                            })
                            .unwrap_or(0);
                        for warning in &data.warnings {
                            eprintln!("{warning}");
                        }
                        self.error = (!data.warnings.is_empty()).then(|| data.warnings.join("\n"));
                        self.phase = if data.units.is_empty() {
                            "Empty document"
                        } else {
                            "Ready"
                        };
                        if data
                            .editions
                            .iter()
                            .all(|edition| Some(&edition.name) != self.selected.as_ref())
                        {
                            self.selected =
                                data.editions.first().map(|edition| edition.name.clone());
                        }
                        if self.unit >= data.units.len() {
                            self.unit = 0;
                        }
                        self.display = Some((revision, Arc::new(data)));
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        self.phase = "Build failed";
                        self.error = Some(error.to_string());
                    }
                }
            }
            Finished::Book(book, result, elapsed) => {
                let current = self.current().cloned();
                if let Some(data) = current
                    && self.schedule.revision() == book.revision
                {
                    self.check(book.revision, &data);
                }
                if let Some(waiters) = self.schedule.finish_book(&book) {
                    self.last_book_ms = Some((book.clone(), elapsed));
                    if let Err(error) = &result {
                        eprintln!("{}: {error}", book.edition);
                    }
                    if let Ok(bytes) = &result {
                        self.last_book = Some((book.clone(), bytes.clone()));
                    }
                    self.books.insert(book.edition, result.clone());
                    for request in waiters {
                        respond_pdf(request, &result);
                    }
                }
            }
            Finished::Chapter(book, unit, result, elapsed) => {
                self.chapter_active = false;
                if let Some(data) = self.current().cloned()
                    && self.schedule.revision() == book.revision
                    && self.check(book.revision, &data)
                {
                    self.last_chapter_ms = Some((book.clone(), unit, elapsed));
                    if let Err(error) = &result {
                        eprintln!("{}: {error}", book.edition);
                    }
                    self.chapters.insert((book.edition, unit), result);
                }
            }
        }
    }

    fn request(&mut self, mut request: Request) {
        self.observe();
        let url = request.url().to_owned();
        match (request.method(), url.as_str()) {
            (&Method::Get, "/") => http::bootstrap(request),
            (&Method::Get, "/state") => self.state(request),
            (&Method::Post, "/export" | "/selection") => {
                let Some(body) = http::body(&mut request) else {
                    return http::text(request, 400, "Invalid JSON request");
                };
                let (Some(revision), Some(edition)) =
                    (body["revision"].as_u64(), body["edition"].as_str())
                else {
                    return http::text(request, 400, "Expected revision and edition");
                };
                if url == "/export" {
                    self.export(
                        request,
                        Book {
                            revision,
                            edition: edition.into(),
                        },
                    );
                } else if revision == self.schedule.revision()
                    && let Some(data) = self.current()
                    && data.editions.iter().any(|entry| entry.name == edition)
                {
                    let selected_unit = body["unit"].as_u64().and_then(|id| data.unit_index(id));
                    self.selected = Some(edition.into());
                    if let Some(unit) = selected_unit {
                        self.unit = unit;
                    }
                    http::text(request, 204, "");
                } else {
                    http::text(request, 409, CONFLICT);
                }
            }
            (&Method::Get, _) => self.read(request, &url),
            _ => http::text(request, 404, "Not found"),
        }
    }

    fn state(&self, request: Request) {
        let display = self.display.as_ref().map(|(revision, data)| {
            json!({
                "revision": revision,
                "units": data.units.iter().map(|unit| json!({
                    "id": unit.id.to_string(), "title": unit.title, "blocks": unit.frame.blocks,
                })).collect::<Vec<_>>(),
            })
        });
        let editions = self
            .display
            .as_ref()
            .map(|(_, data)| {
                data.editions
                    .iter()
                    .map(|edition| edition.name.as_str())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        http::json(
            request,
            &json!({
                "revision": self.schedule.revision(),
                "display": display,
                "editions": editions,
                "exportable": self.current().is_some_and(|data| !data.editions.is_empty()),
                "error": self.error,
                "phase": self.phase,
                "live": self.execution == Some(Execution::Run),
            "observedAtMs": self.observed_at,
            "verificationMs": self.last_scan_ms,
            "capture": self.current().map(|data| data.metrics()),
            "rendering": self.schedule.rendering().map(|book| json!({
                "revision": book.revision, "edition": book.edition,
            })),
            "queuedExports": self.schedule.queued(),
            "printError": self.selected.as_ref().and_then(|key| self.books.get(key)).and_then(|result| result.as_ref().err()),
            "chapterError": self.selected.as_ref().and_then(|key| self.chapters.get(&(key.clone(), self.unit))).and_then(|result| result.as_ref().err()),
            "bookRender": self.last_book_ms.as_ref().map(|(book, elapsed)| json!({
                "revision": book.revision, "edition": book.edition, "durationMs": elapsed,
            })),
            "chapterRender": self.last_chapter_ms.as_ref().map(|(book, unit, elapsed)| json!({
                "revision": book.revision, "edition": book.edition, "unit": unit, "durationMs": elapsed,
            })),
                "previousBook": self.last_book.as_ref().map(|(book, _)| json!({
                    "revision": book.revision, "edition": book.edition,
                })),
            }),
        );
    }

    fn read(&self, request: Request, path: &str) {
        let parts: Vec<_> = path.split('/').collect();
        if let ["", "assets", revision, id] = *parts.iter().as_slice() {
            let resource = self
                .current()
                .filter(|_| revision.parse::<u64>() == Ok(self.schedule.revision()))
                .and_then(|data| data.asset(id));
            return match resource {
                Some(asset) => http::send(request, 200, &asset.media_type, asset.bytes.clone()),
                None => http::text(request, 404, "Asset unavailable"),
            };
        }
        if let ["", "unit", revision, unit] = *parts.iter().as_slice() {
            let data = self
                .display
                .as_ref()
                .filter(|(passed, _)| revision.parse::<u64>() == Ok(*passed))
                .and_then(|(_, data)| {
                    unit.parse::<u64>()
                        .ok()
                        .and_then(|id| data.unit_index(id))
                        .and_then(|unit| data.unit(unit))
                });
            return match data {
                Some(value) => http::json(request, &value),
                None => http::text(request, 409, CONFLICT),
            };
        }
        if let ["", view @ ("book" | "chapter"), revision, key, unit] = *parts.iter().as_slice() {
            let edition = url::form_urlencoded::parse(key.as_bytes())
                .next()
                .map(|(key, _)| key);
            if let Some(edition) = edition
                && let Ok(revision) = revision.parse::<u64>()
            {
                if revision == self.schedule.revision() {
                    let result = if view == "book" {
                        self.books.get(edition.as_ref())
                    } else {
                        unit.parse::<u64>()
                            .ok()
                            .and_then(|id| self.current()?.unit_index(id))
                            .and_then(|unit| self.chapters.get(&(edition.to_string(), unit)))
                    };
                    if let Some(result) = result {
                        return respond_pdf(request, result);
                    }
                }
                if view == "book"
                    && let Some((book, bytes)) = &self.last_book
                    && book.revision == revision
                    && book.edition == edition
                {
                    return http::send(request, 200, "application/pdf", bytes.clone());
                }
            }
            return http::text(request, 409, "PDF is still building");
        }
        http::text(request, 404, "Not found");
    }

    fn export(&mut self, request: Request, book: Book) {
        if book.revision != self.schedule.revision() {
            return http::text(request, 409, CONFLICT);
        }
        if self.phase == "Build failed" {
            return http::text(
                request,
                422,
                self.error.as_deref().unwrap_or("Build failed"),
            );
        }
        let Some(data) = self.current().cloned() else {
            return http::text(request, 409, CONFLICT);
        };
        if !data
            .editions
            .iter()
            .any(|edition| edition.name == book.edition)
            || !self.check(book.revision, &data)
        {
            return http::text(request, 409, CONFLICT);
        }
        if let Some(Ok(bytes)) = self.books.get(&book.edition) {
            return http::send(request, 200, "application/pdf", bytes.clone());
        }
        self.books.remove(&book.edition);
        if let Err(request) = self.schedule.enqueue(book, request) {
            http::text(request, 409, CONFLICT);
        }
    }
}

fn render(job: PrintInput) -> Rendered {
    match scriptorium_pdf::render(job) {
        Ok(pdf) => {
            for diagnostic in pdf.diagnostics {
                eprintln!("{}", diagnostic.message);
            }
            Ok(pdf.bytes.into())
        }
        Err(error) => Err(error.to_string()),
    }
}

fn respond_pdf(request: Request, result: &Rendered) {
    match result {
        Ok(bytes) => http::send(request, 200, "application/pdf", bytes.clone()),
        Err(error) => http::text(request, 422, error),
    }
}

fn epoch_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
