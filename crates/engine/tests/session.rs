//! The document service as the user interface sees it.

mod common;

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use common::{book, temp};
use kokodoc_engine::render::{Renderer, TileId};
use kokodoc_engine::search::{Place, Query};
use kokodoc_engine::session::{Phase, Session};

fn open(path: &std::path::Path) -> (Renderer, Session) {
    let renderer = Renderer::new(|| {});
    let session = Session::open(path, &renderer, Arc::new(|| {}));
    (renderer, session)
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(20), "waiting too long for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn pages_are_measured_and_drawn() {
    let path = temp("session-open.pdf");
    book(&path, 200, None);
    let (renderer, session) = open(&path);
    wait("measuring", || {
        let pages = session.status().pages;
        pages.len() == 200 && pages.entries.iter().all(|p| p.measured)
    });
    let status = session.status();
    assert_eq!(status.phase, Phase::Ready);
    // Every tenth page of the sample is in landscape format.
    assert!(status.pages.entries[9].width > status.pages.entries[9].height);
    assert!(status.pages.entries[8].width < status.pages.entries[8].height);

    let tiles: Vec<TileId> =
        (0..20).map(|i| TileId::new(status.pages.entries[i * 10].key, 0.5, 0, 0, 100, 100)).collect();
    renderer.set_wanted(session.shared(), tiles.clone());
    let mut drawn = Vec::new();
    wait("drawing", || {
        drawn.extend(renderer.take_results());
        drawn.len() == 20
    });
    assert!(tiles.iter().all(|t| drawn.iter().any(|d| d.id == *t)));
    assert!(drawn.iter().all(|d| d.rgba.chunks(4).any(|p| p[0] < 100)), "every page shows something dark");
}

#[test]
fn two_windows_share_the_pool_without_cancelling_each_other() {
    let paths = [temp("first-window.pdf"), temp("second-window.pdf")];
    for path in &paths {
        book(path, 24, None);
    }
    let renderer = Renderer::for_windows();
    let sessions = paths.map(|p| Session::open(&p, &renderer, Arc::new(|| {})));
    wait("two documents", || sessions.iter().all(|s| s.status().phase == Phase::Ready));
    let [a, b] = sessions.each_ref().map(|session| {
        session.status().pages.entries.iter().map(|page| TileId::new(page.key, 0.5, 0, 0, 100, 100)).collect::<Vec<_>>()
    });
    renderer.set_wanted_in(1, sessions[0].shared(), a.clone());
    renderer.set_wanted_in(2, sessions[1].shared(), b.clone());
    let mut drawn = Vec::new();
    wait("both windows", || {
        drawn.extend(renderer.take_results());
        drawn.len() == a.len() + b.len()
    });
    assert!(a.iter().chain(&b).all(|id| drawn.iter().any(|tile| tile.id == *id)));
    renderer.set_wanted_in(2, sessions[0].shared(), a.clone());
    renderer.clear_window(1);
    let [_first, second] = sessions;
    drop(second);
    wait("closing a different window", || renderer.is_idle());
    assert_eq!(renderer.take_results().len(), a.len());
    renderer.shutdown();
}

#[test]
fn search_finds_every_page() {
    let path = temp("session-search.pdf");
    book(&path, 300, None);
    let (_renderer, session) = open(&path);
    wait("opening", || session.status().phase == Phase::Ready);

    let search = session.search(Query::new("page").unwrap(), 150);
    wait("searching", || search.is_finished());
    assert_eq!(search.hit_count(), 300);
    assert_eq!(search.nearest(), Some(Place { page: 150, number: 0 }));
    assert_eq!(search.position(Place { page: 7, number: 0 }), 7);
    assert_eq!(search.place(299), Some(Place { page: 299, number: 0 }));

    // The second search uses the remembered text.
    let search = session.search(Query::new("Page 123").unwrap(), 0);
    wait("searching again", || search.is_finished());
    assert_eq!(search.hit_count(), 1);
    let (page, hit) = search.slice(0..1).remove(0);
    assert_eq!((page, hit.found.as_str()), (122, "Page 123"));

    // The closest result after the start comes first, no matter which page is ready first.
    for from in (0..300).step_by(7) {
        let search = session.search(Query::new("Page").unwrap(), from);
        wait("the closest result", || search.nearest().is_some());
        assert_eq!(search.nearest(), Some(Place { page: from, number: 0 }));
    }
    let search_from_the_end = session.search(Query::new("Page 5").unwrap(), 299);
    wait("the first result from the beginning", || search_from_the_end.nearest().is_some());
    assert_eq!(search_from_the_end.nearest().map(|place| place.page), Some(4));

    // Shapes of the result on the page.
    let key = search.key(Place { page, number: 0 }).unwrap();
    wait("page details", || session.page_details(key).is_some());
    let quads = search.query.locate(&session.page_details(key).unwrap().text);
    assert_eq!((quads.len(), quads[0].len()), (1, 1));
}

#[test]
fn text_of_many_pages_comes_in_order() {
    let path = temp("session-text.pdf");
    book(&path, 60, None);
    let (_renderer, session) = open(&path);
    wait("opening", || session.status().phase == Phase::Ready);
    let (send, receive) = mpsc::channel();
    session.collect_text((1, 5), (58, 4), move |text| send.send(text).unwrap());
    let text = receive.recv_timeout(Duration::from_secs(20)).unwrap();
    let lines: Vec<&str> = text.split("\r\n").collect();
    assert_eq!((lines[0], lines[1]), ("2", "Second line"));
    assert_eq!(lines[2], "Page 3");
    assert_eq!(lines.last(), Some(&"Page"));
    assert_eq!(lines.len(), 2 + 56 * 2 + 1);
}

#[test]
fn password_is_asked_until_it_fits() {
    let path = temp("session-password.pdf");
    book(&path, 3, Some("тайна"));
    let (_renderer, session) = open(&path);
    wait("the question", || session.status().phase == Phase::NeedsPassword { file: path.clone(), wrong: false });
    session.enter_password("неверно");
    wait("the second question", || session.status().phase == Phase::NeedsPassword { file: path.clone(), wrong: true });
    session.enter_password("тайна");
    wait("opening", || session.status().phase == Phase::Ready);
    // The copies of the file used by other threads know the password as well.
    let search = session.search(Query::new("page 2").unwrap(), 0);
    wait("searching", || search.is_finished());
    assert_eq!(search.hit_count(), 1);
}

#[test]
fn unreadable_files_are_reported() {
    let path = temp("session-bad.pdf");
    std::fs::write(&path, "no pdf at all").unwrap();
    let (_renderer, session) = open(&path);
    wait("the failure", || matches!(session.status().phase, Phase::Failed(_)));
}
