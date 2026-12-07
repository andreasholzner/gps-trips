//! US-116: the long-running console programs — `backup`, `qmapshack_export`
//! and `places_build` — report their progress: a line as each step starts,
//! and, in a terminal, one line that updates in place while a step loops.
//! The commands send it to stderr; here it goes to a buffer, once as to a
//! terminal and once as to a log file.

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use trip_archive::progress::Progress;
use trip_archive::server::backup::client::{self, Options};
use trip_archive::server::places::{build, PlaceWriter};
use trip_archive::server::qmapshack::{self, config::ExportConfig};

use crate::common::{import_request_with_photos, send, serve, test_app, SAMPLE_GPX, TEST_PASSWORD};

const PHOTO: &[u8] = include_bytes!("../fixtures/geotagged.jpg");

/// What a `Progress` wrote, readable while the `Progress` still holds it.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// A `Progress` writing to a buffer, as to a terminal when `terminal`.
fn progress(terminal: bool) -> (Progress, Captured) {
    let out = Captured::default();
    (Progress::new(Box::new(out.clone()), terminal), out)
}

/// The step lines of a run to a log file, in order.
fn step_lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// The last state each line of a terminal run was drawn in: what stays on
/// the screen once each step is over.
fn screen(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            let last = line.rsplit('\r').next().unwrap_or(line);
            last.replace("\x1b[2K", "")
        })
        .collect()
}

// ── backup ───────────────────────────────────────────────────────────────────

async fn archive_with_one_photo() -> (String, tempfile::TempDir) {
    let (app, dir) = test_app().await;
    let response = send(
        &app,
        import_request_with_photos(SAMPLE_GPX, &[("photo.jpg", PHOTO)]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    (serve(app).await, dir)
}

fn backup_options(url: &str, target: &std::path::Path) -> Options {
    Options {
        url: url.to_owned(),
        password: TEST_PASSWORD.to_owned(),
        target: target.to_path_buf(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn us116_backup_names_each_step_as_it_starts() {
    let (url, _server) = archive_with_one_photo().await;
    let target = tempfile::tempdir().unwrap();
    let (progress, out) = progress(false);

    client::run(&backup_options(&url, target.path()), &progress)
        .await
        .unwrap();
    progress.finish();

    assert_eq!(
        step_lines(&out.text()),
        [
            "Signing in…",
            "Downloading the database snapshot…",
            "Fetching 2 of 2 photo files…",
            "Removing photo files the snapshot no longer names…",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn us116_backup_says_when_no_photo_needs_fetching() {
    let (url, _server) = archive_with_one_photo().await;
    let target = tempfile::tempdir().unwrap();
    client::run(&backup_options(&url, target.path()), &Progress::silent())
        .await
        .unwrap();
    let (progress, out) = progress(false);

    client::run(&backup_options(&url, target.path()), &progress)
        .await
        .unwrap();
    progress.finish();

    assert!(
        out.text().contains("Fetching 0 of 2 photo files…\n"),
        "{}",
        out.text()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn us116_backup_in_a_terminal_counts_the_photos_and_bytes_fetched() {
    let (url, _server) = archive_with_one_photo().await;
    let target = tempfile::tempdir().unwrap();
    let (progress, out) = progress(true);

    client::run(&backup_options(&url, target.path()), &progress)
        .await
        .unwrap();
    progress.finish();

    let text = out.text();
    assert!(text.contains('\r'), "drawn in place: {text:?}");
    let screen = screen(&text);
    assert_eq!(screen.len(), 4, "one line per step: {screen:?}");
    let fetching = &screen[2];
    assert!(
        fetching.starts_with("Fetching 2 of 2 photo files… 2/2,"),
        "{fetching:?}"
    );
    assert!(
        fetching.contains(" kB,") || fetching.contains(" MB,"),
        "{fetching:?}"
    );
}

// ── qmapshack_export ─────────────────────────────────────────────────────────

fn export_config(dir: &tempfile::TempDir) -> ExportConfig {
    crate::us36_qmapshack_export::config_for(dir, "export.db")
}

#[tokio::test(flavor = "multi_thread")]
async fn us116_the_export_names_each_step_as_it_starts() {
    let (url, _server) = archive_with_one_photo().await;
    let dir = tempfile::tempdir().unwrap();
    let (progress, out) = progress(false);

    qmapshack::run_export(&url, TEST_PASSWORD, &export_config(&dir), &progress)
        .await
        .unwrap();
    progress.finish();

    assert_eq!(
        step_lines(&out.text()),
        [
            "Signing in…",
            "Reading the archive's trips and collections…",
            "Opening the QMapShack database…",
            "Writing 1 trip…",
            "Writing 0 collections…",
            "Removing items no longer in the archive…",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn us116_the_export_in_a_terminal_counts_the_trips_written() {
    let (url, _server) = archive_with_one_photo().await;
    let dir = tempfile::tempdir().unwrap();
    let (progress, out) = progress(true);

    qmapshack::run_export(&url, TEST_PASSWORD, &export_config(&dir), &progress)
        .await
        .unwrap();
    progress.finish();

    let screen = screen(&out.text());
    assert!(screen[3].starts_with("Writing 1 trip… 1/1,"), "{screen:?}");
    assert!(
        screen[4].starts_with("Writing 0 collections… 0/0,"),
        "{screen:?}"
    );
}

// ── places_build ─────────────────────────────────────────────────────────────

/// A place-name register of Kartverket's holding `summits` summits.
fn register(dir: &tempfile::TempDir, summits: usize) -> std::path::PathBuf {
    let sted = r#"<gml:featureMember><app:Sted gml:id="x">
        <app:identifikasjon><app:Identifikasjon><app:lokalId>9</app:lokalId></app:Identifikasjon></app:identifikasjon>
        <app:posisjon><gml:Point><gml:pos>69.562045 19.358217</gml:pos></gml:Point></app:posisjon>
        <app:stedsnavn><app:Stedsnavn><app:navnestatus>hovednavn</app:navnestatus><app:språk>norsk</app:språk><app:skrivemåte><app:Skrivemåte><app:komplettskrivemåte>Tind</app:komplettskrivemåte></app:Skrivemåte></app:skrivemåte></app:Stedsnavn></app:stedsnavn>
        <app:navneobjekttype>fjell</app:navneobjekttype>
        <app:språkprioritering>norsk</app:språkprioritering>
        <app:stedsnummer>{number}</app:stedsnummer>
    </app:Sted></gml:featureMember>"#;
    let stedene: String = (0..summits)
        .map(|number| sted.replace("{number}", &number.to_string()))
        .collect();
    let gml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><gml:FeatureCollection xmlns:app="a" xmlns:gml="g">{stedene}</gml:FeatureCollection>"#
    );
    let path = dir.path().join("Basisdata_Stedsnavn.gml");
    std::fs::write(&path, gml).unwrap();
    path
}

#[tokio::test]
async fn us116_places_build_names_each_source_it_reads() {
    let dir = tempfile::tempdir().unwrap();
    let gml = register(&dir, 3);
    let mut writer = PlaceWriter::create(&dir.path().join("places.sqlite"))
        .await
        .unwrap();
    let (progress, out) = progress(false);

    build::add_kartverket(&mut writer, &gml, &progress)
        .await
        .unwrap();
    progress.finish();

    assert_eq!(
        step_lines(&out.text()),
        ["Reading Basisdata_Stedsnavn.gml…"]
    );
}

#[tokio::test]
async fn us116_places_build_in_a_terminal_counts_what_it_reads_and_the_time() {
    let dir = tempfile::tempdir().unwrap();
    let gml = register(&dir, 3);
    let mut writer = PlaceWriter::create(&dir.path().join("places.sqlite"))
        .await
        .unwrap();
    let (progress, out) = progress(true);

    build::add_kartverket(&mut writer, &gml, &progress)
        .await
        .unwrap();
    progress.finish();

    assert_eq!(
        screen(&out.text()),
        ["Reading Basisdata_Stedsnavn.gml… 3 places, 0:00"]
    );
}
