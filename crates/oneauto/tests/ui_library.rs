// SPDX-License-Identifier: GPL-3.0-or-later
//! Tasks 23, 25 and 30 and O-11 on screen, inside the shell: Media home's sources, a source's page and its ways in,
//! the lists, search with the on-screen keyboard, album art in the rows and on Now Playing, and saving the queue.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oneauto::media::browse::Kind;
use oneauto::media::library::{Entry, Index, Library};
use oneauto::media::player::Cmd;
use oneauto::media::queue::{QItem, Repeat};
use oneauto::media::sources::Source;
use oneauto::media::tags::Tags;
use oneauto::ui::keyboard::{Key, Keyboard, Layout};
use oneauto::ui::*;

/// A UI with its shell loaded (tier 2), as the display thread has it once the first frame is up.
fn shell(w: u32, h: u32) -> Ui {
    let mut ui = Ui::new(w, h);
    ui.load_shell(false);
    ui
}

fn tap(ui: &mut Ui, x: i32, y: i32) -> Vec<UiAction> {
    ui.input(UiInput::Pointer { x, y, down: true });
    ui.input(UiInput::Pointer { x, y, down: false });
    ui.take_actions()
}

fn press(ui: &mut Ui, keys: &[UiKey]) -> Vec<UiAction> {
    keys.iter().for_each(|&k| ui.input(UiInput::Key(k)));
    ui.take_actions()
}

fn draw(ui: &mut Ui, w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    ui.redraw();
    ui.render_into(&mut buf);
    buf
}

fn song(rel: &str, title: &str, artist: &str, album: &str, track: u32) -> Entry {
    let tags = Tags { title: Some(title.into()), artist: Some(artist.into()), album: Some(album.into()), track: Some(track), duration_ms: Some(200_000), ..Tags::default() };
    Entry { rel: rel.into(), size: 1, mtime: 0, kind: Kind::Audio, tags }
}

fn source(id: &str, root: &Path) -> Source {
    Source { id: id.into(), root: root.into(), name: "Stick".into(), bytes: 0, removable: true }
}

/// Two artists, three albums, and a video, on one stick.
fn view() -> MediaView {
    let entries = vec![
        song("Beatles/Help/1.mp3", "Help!", "The Beatles", "Help!", 1),
        song("Beatles/Help/2.mp3", "The Night Before", "The Beatles", "Help!", 2),
        song("Beatles/Abbey/1.mp3", "Come Together", "The Beatles", "Abbey Road", 1),
        song("Bjork/Debut/1.mp3", "Human Behaviour", "Björk", "Debut", 1),
        Entry { rel: "Videos/trip.mkv".into(), size: 1, mtime: 0, kind: Kind::Video, tags: Tags { title: Some("trip".into()), ..Tags::default() } },
    ];
    let lib = Library::new(vec![("usb-1".into(), Arc::new(Index { entries }))]);
    MediaView { sources: vec![source("usb-1", Path::new("/run/media/usb-1"))], library: Some(Arc::new(lib)), ..Default::default() }
}

fn item(rel: &str) -> QItem {
    QItem { source: "usb-1".into(), rel: rel.into() }
}

/// The media page's measures, as pages.slint lays it out in the page area: its rectangle, a target's size
/// (`Theme.tap`) and the gap.
struct Page {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    tap: f32,
    gap: f32,
}

fn page(kind: PageKind, w: u32, h: u32) -> Page {
    let (x, y, pw, ph) = page_rect(kind, w, h);
    let u = h as f32 / 480.0;
    Page { x, y, w: pw, h: ph, tap: (64.0 * u).max(64.0), gap: 8.0 * u }
}

/// The header's middle line, and row `i`'s middle, on a normal page.
fn header_y(w: u32, h: u32) -> i32 {
    let p = page(PageKind::Normal, w, h);
    p.y + (p.tap / 2.0) as i32
}

fn row_y(w: u32, h: u32, i: usize) -> i32 {
    let p = page(PageKind::Normal, w, h);
    p.y + (p.tap + p.gap + (i as f32 + 0.5) * p.tap) as i32
}

/// The middle of tile `i` of `n` (the first `strips` of them Continue's short ones), as media.slint's TileGrid lays
/// them out under the header: the strips in one row, the rest in two or three columns filling the height.
fn tile(w: u32, h: u32, i: usize, n: usize, strips: usize) -> (i32, i32) {
    let p = page(PageKind::Normal, w, h);
    let (top, width, height) = (p.y as f32 + p.tap + p.gap, p.w as f32, p.h as f32 - p.tap - p.gap);
    if i < strips {
        let sw = (width - p.gap * (strips as f32 - 1.0)) / strips as f32;
        return ((p.x as f32 + i as f32 * (sw + p.gap) + sw / 2.0) as i32, (top + p.tap / 2.0) as i32);
    }
    let (j, n) = (i - strips, n - strips);
    let cols = if n <= 2 { 2 } else { 3 };
    let rows = n.div_ceil(cols);
    let grid = if strips > 0 { p.tap + p.gap } else { 0.0 };
    let tw = (width - p.gap * (cols as f32 - 1.0)) / cols as f32;
    let th = (p.tap * 1.6).max((height - grid - p.gap * (rows as f32 - 1.0)) / rows as f32);
    let (c, r) = ((j % cols) as f32, (j / cols) as f32);
    ((p.x as f32 + c * (tw + p.gap) + tw / 2.0) as i32, (top + grid + r * (th + p.gap) + th / 2.0) as i32)
}

/// A source's page's ways in, in order: Artists, Albums, Songs, Videos, Playlists, Folders.
const WAYS: usize = 6;

/// Taps way in `i` on a source's page with no Continue.
fn way(ui: &mut Ui, w: u32, h: u32, i: usize) -> Vec<UiAction> {
    let (x, y) = tile(w, h, i, WAYS, 0);
    tap(ui, x, y)
}

/// The source's page, reached as the maintainer does: Media, then the stick's tile.
fn source_page(ui: &mut Ui, w: u32, h: u32) {
    ui.set_screen(Screen::Media);
    let (x, y) = tile(w, h, 1, 2, 1); // f-radio: after the radio's strip
    assert_eq!(tap(ui, x, y), [UiAction::OpenLibrary], "the stick's tile");
    ui.set_screen(Screen::Library);
}

/// The distinct actions met tapping down the list's middle, on a normal page.
fn column(ui: &mut Ui, w: u32, h: u32) -> Vec<UiAction> {
    let p = page(PageKind::Normal, w, h);
    let mut seen: Vec<UiAction> = Vec::new();
    for y in (p.y + p.tap as i32..p.y + p.h).step_by(4) {
        for a in tap(ui, p.x + p.w / 2, y) {
            if !seen.contains(&a) {
                seen.push(a);
            }
        }
    }
    seen
}

/// The header's actions, left to right, across the page.
fn header(ui: &mut Ui, w: u32, h: u32) -> Vec<UiAction> {
    let p = page(PageKind::Normal, w, h);
    let mut seen: Vec<UiAction> = Vec::new();
    for x in (p.x..p.x + p.w).step_by(4) {
        for a in tap(ui, x, header_y(w, h)) {
            if seen.last() != Some(&a) {
                seen.push(a);
            }
        }
    }
    seen
}

/// O-11: Media home is the sources as tiles: the stick's opens its page (before its library is built too); with a
/// phone, Android Auto's media comes first and opens the projection. The knob: Back, then the tiles.
#[test]
fn media_home_tiles_open_a_source() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_screen(Screen::Media);
    ui.set_media(&MediaView { library: None, ..view() });
    // f-radio: the radio's strip first.
    let (x, y) = tile(w, h, 0, 2, 1);
    assert_eq!(tap(&mut ui, x, y), [UiAction::OpenRadio], "the radio");
    let (x, y) = tile(w, h, 1, 2, 1);
    assert_eq!(tap(&mut ui, x, y), [UiAction::OpenLibrary], "before the library is built");
    ui.set_media(&view());
    assert_eq!(header(&mut ui, w, h), [UiAction::Home]);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [UiAction::OpenLibrary]);
    ui.set_phone(true);
    let (x, y) = tile(w, h, 1, 3, 1);
    assert_eq!(tap(&mut ui, x, y), [UiAction::BackToAndroidAuto], "Android Auto's media");
    let (x, y) = tile(w, h, 2, 3, 1);
    assert_eq!(tap(&mut ui, x, y), [UiAction::OpenLibrary]);
    // Each tile is a large target.
    let (cx, cy) = tile(w, h, 2, 3, 1);
    let wide = (cx - 200..cx + 200).filter(|&x| tap(&mut ui, x, cy) == [UiAction::OpenLibrary]).count();
    let tall = (cy - 200..cy + 200).filter(|&y| tap(&mut ui, cx, y) == [UiAction::OpenLibrary]).count();
    assert!(wide >= 200 && tall >= 128, "{wide} x {tall} px");
}

/// O-11: a source's page has the library's ways in and Folders as tiles; each list drills down to a song that plays.
#[test]
fn source_page_ways_in_and_drilldown() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&view());
    source_page(&mut ui, w, h);
    let mid = page(PageKind::Normal, w, h).x + page(PageKind::Normal, w, h).w / 2;
    // Artists; an artist's albums, then an album's songs (places shown by the UI itself); a song plays.
    assert_eq!(way(&mut ui, w, h, 0), [], "Artists");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [], "Björk, before The Beatles");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [], "her one album");
    assert_eq!(column(&mut ui, w, h), [UiAction::Media(Cmd::PlayItems(vec![item("Bjork/Debut/1.mp3")], 0))]);
    // Back steps back through the places, to the source's page, then to Media.
    assert_eq!(press(&mut ui, &[UiKey::Back, UiKey::Back, UiKey::Back]), []);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenMedia]);
    // Albums by name; an album's songs by track.
    way(&mut ui, w, h, 1);
    tap(&mut ui, mid, row_y(w, h, 1)); // Debut, after Abbey Road
    assert_eq!(column(&mut ui, w, h), [UiAction::Media(Cmd::PlayItems(vec![item("Bjork/Debut/1.mp3")], 0))]);
    press(&mut ui, &[UiKey::Back]);
    tap(&mut ui, mid, row_y(w, h, 2));
    let help = vec![item("Beatles/Help/1.mp3"), item("Beatles/Help/2.mp3")];
    assert_eq!(column(&mut ui, w, h), [UiAction::Media(Cmd::PlayItems(help.clone(), 0)), UiAction::Media(Cmd::PlayItems(help.clone(), 1))]);
    // Songs: all of them by title, a tap playing the songs from it on.
    assert_eq!(press(&mut ui, &[UiKey::Back, UiKey::Back]), [], "the source's page again");
    way(&mut ui, w, h, 2);
    let all = column(&mut ui, w, h);
    assert_eq!(all.len(), 4, "{all:?}");
    let titles = [item("Beatles/Abbey/1.mp3"), item("Beatles/Help/1.mp3"), item("Bjork/Debut/1.mp3"), item("Beatles/Help/2.mp3")];
    assert_eq!(all[0], UiAction::Media(Cmd::PlayItems(titles.to_vec(), 0)));
    assert_eq!(all[3], UiAction::Media(Cmd::PlayItems(vec![item("Beatles/Help/2.mp3")], 0)));
    assert_eq!(press(&mut ui, &[UiKey::Back]), []);
    way(&mut ui, w, h, 3);
    assert_eq!(column(&mut ui, w, h), [UiAction::Media(Cmd::PlayItems(vec![item("Videos/trip.mkv")], 0))]);
    // Folders: the drive's own, from its root.
    press(&mut ui, &[UiKey::Back]);
    assert_eq!(way(&mut ui, w, h, 5), [UiAction::Browse("usb-1".into(), "".into())]);
    // The knob on the source's page: Back, the search field, then the tiles; on a list: Back, the field, the rows.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [], "Albums");
    assert_eq!(press(&mut ui, &[UiKey::Prev; 9].iter().chain(&[UiKey::Next; 4]).chain(&[UiKey::Enter]).copied().collect::<Vec<_>>()), [], "the third album, Help!");
    // Now Playing's Back returns to the library, where it was left.
    ui.set_screen(Screen::NowPlaying);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenLibrary]);
    ui.set_screen(Screen::Library);
    assert_eq!(column(&mut ui, w, h), [UiAction::Media(Cmd::PlayItems(help.clone(), 0)), UiAction::Media(Cmd::PlayItems(help, 1))]);
    // Across the header of the source's page: Back, and the search field, which brings the keyboard up.
    let mut ui = shell(w, h);
    ui.set_media(&view());
    source_page(&mut ui, w, h);
    assert_eq!(header(&mut ui, w, h), [UiAction::OpenMedia]);
    assert_eq!(ui.entry_text().as_deref(), Some(""));
}

#[test]
fn library_without_one_says_so() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&MediaView { library: None, ..view() });
    source_page(&mut ui, w, h);
    assert_eq!(way(&mut ui, w, h, 0), [], "Artists");
    assert_eq!(column(&mut ui, w, h), [], "none yet");
    ui.set_media(&view());
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Next, UiKey::Enter]), [], "the first artist");
}

#[test]
fn keyboard_types_and_backspaces() {
    let mut k = Keyboard::new(Layout::Qwerty, "", 8);
    let at = |k: &Keyboard, key: Key| k.caps().iter().position(|c| c.key == key).unwrap();
    for c in "hi".chars() {
        let i = at(&k, Key::Char(c));
        assert!(!k.press(i));
    }
    k.press(at(&k, Key::Shift));
    assert_eq!(k.caps()[at(&k, Key::Char('a'))].label, "A", "Shift shows capitals");
    k.press(at(&k, Key::Char('a')));
    k.press(at(&k, Key::Char('b')));
    assert_eq!(k.text(), "hiAb", "one capital, then small again");
    k.press(at(&k, Key::Space));
    k.press(at(&k, Key::Backspace));
    k.press(at(&k, Key::Backspace));
    assert_eq!(k.text(), "hiA");
    k.press(at(&k, Key::Layout));
    assert!(k.caps().iter().any(|c| c.key == Key::Char('7')) && k.caps().iter().all(|c| c.key != Key::Char('q')), "the numeric layout");
    for c in "1+#*9".chars() {
        k.press(at(&k, Key::Char(c)));
    }
    assert_eq!(k.text(), "hiA1+#*9", "at most 8 characters");
    k.press(at(&k, Key::Char('0')));
    assert_eq!(k.text(), "hiA1+#*9");
    assert!(k.press(at(&k, Key::Done)));
    for _ in 0..20 {
        k.press(at(&k, Key::Backspace));
    }
    assert_eq!(k.text(), "", "nothing left to delete is no error");
    // The arrows: along a row, then to the key below or above the middle of this one.
    let mut k = Keyboard::new(Layout::Qwerty, "", 8);
    let label = |k: &Keyboard| k.caps()[k.focus().unwrap()].label.clone();
    k.arrow(UiKey::Down);
    assert_eq!(label(&k), "q", "the first arrow reaches the first key");
    for (arrow, to) in [(UiKey::Right, "w"), (UiKey::Down, "s"), (UiKey::Down, "z"), (UiKey::Down, "Space"), (UiKey::Down, "Space"), (UiKey::Right, "Done"), (UiKey::Right, "Done"), (UiKey::Up, "Delete"), (UiKey::Up, "l"), (UiKey::Up, "p"), (UiKey::Left, "o"), (UiKey::Up, "o")] {
        k.arrow(arrow);
        assert_eq!(label(&k), to, "{arrow:?}");
    }
}

/// The middle of `key` as pages.slint lays the keyboard out while typing: the page goes tall, and the keyboard is its
/// foot, four rows of `Theme.tap`, keys in twentieths of the page's width.
fn key_centre(w: u32, h: u32, k: &Keyboard, key: Key) -> (i32, i32) {
    let c = k.caps().into_iter().find(|c| c.key == key).unwrap();
    let p = page(PageKind::Tall, w, h);
    let top = p.y as f32 + p.h as f32 - p.tap * 4.0;
    let unit = p.w as f32 / 20.0;
    ((p.x as f32 + (f32::from(c.x) + f32::from(c.w) / 2.0) * unit) as i32, (top + (f32::from(c.row) + 0.5) * p.tap) as i32)
}

fn type_on(ui: &mut Ui, w: u32, h: u32, text: &str) {
    for c in text.chars() {
        let key = if c == ' ' { Key::Space } else { Key::Char(c) };
        let (x, y) = key_centre(w, h, &Keyboard::new(Layout::Qwerty, "", 1), key);
        assert_eq!(tap(ui, x, y), []);
    }
}

#[test]
fn search_types_and_finds() {
    for (w, h) in [(800u32, 480u32), (1920, 1080)] {
        let mut ui = shell(w, h);
        ui.set_media(&view());
        source_page(&mut ui, w, h);
        let mid = page(PageKind::Normal, w, h).x + page(PageKind::Normal, w, h).w / 2;
        assert_eq!(ui.entry_text(), None);
        // The search field: the keyboard comes up, and each key typed searches again.
        assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), []);
        assert_eq!(ui.entry_text().as_deref(), Some(""));
        type_on(&mut ui, w, h, "beat");
        assert_eq!(ui.entry_text().as_deref(), Some("beat"));
        let (x, y) = key_centre(w, h, &Keyboard::new(Layout::Qwerty, "", 1), Key::Done);
        tap(&mut ui, x, y);
        assert_eq!(ui.entry_text(), None, "Done puts the keyboard away");
        // The artist is the one hit, under its heading (g-batch): a tap on the heading does nothing; on the artist it
        // shows the artist's albums, and the first of them its songs.
        assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), []);
        assert_eq!(tap(&mut ui, mid, row_y(w, h, 1)), []);
        assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [], "Abbey Road");
        assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [UiAction::Media(Cmd::PlayItems(vec![item("Beatles/Abbey/1.mp3")], 0))]);
        // Back to the results, then the field brings the keyboard back with the query (O-14: the first key shows the
        // focus where it was; turned back to Back, then on to the field).
        assert_eq!(press(&mut ui, &[UiKey::Back, UiKey::Back]), []);
        assert_eq!(press(&mut ui, &[UiKey::Prev, UiKey::Prev, UiKey::Prev, UiKey::Prev, UiKey::Next, UiKey::Enter]), []);
        assert_eq!(ui.entry_text().as_deref(), Some("beat"));
        let (x, y) = key_centre(w, h, &Keyboard::new(Layout::Qwerty, "", 1), Key::Backspace);
        for _ in 0..4 {
            tap(&mut ui, x, y);
        }
        type_on(&mut ui, w, h, "help");
        // The arrows work the keyboard too: down to the bottom row, along to Done, Enter.
        assert_eq!(press(&mut ui, &[UiKey::Down, UiKey::Down, UiKey::Down, UiKey::Down, UiKey::Right, UiKey::Right, UiKey::Enter]), []);
        assert_eq!(ui.entry_text(), None);
        // Albums: Help!, then Songs: the song (g-batch: each under its heading).
        assert_eq!(tap(&mut ui, mid, row_y(w, h, 3)), [UiAction::Media(Cmd::PlayItems(vec![item("Beatles/Help/1.mp3")], 0))]);
        // Back leaves the results for the source's page; Menu while typing goes Home.
        assert_eq!(press(&mut ui, &[UiKey::Back]), []);
        assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenMedia]);
        press(&mut ui, &[UiKey::Prev; 7]);
        assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter, UiKey::Menu]), [UiAction::Home]);
        assert_eq!(ui.entry_text(), None);
    }
}

#[test]
fn save_queue_with_keyboard() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&MediaView { queue: vec![item("a.mp3"), item("b.mp3")], ..view() });
    ui.set_screen(Screen::Queue);
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]), [], "Save brings the keyboard up");
    assert_eq!(ui.entry_text().as_deref(), Some(""));
    let done = key_centre(w, h, &Keyboard::new(Layout::Qwerty, "", 1), Key::Done);
    assert_eq!(tap(&mut ui, done.0, done.1), [], "no name: nothing saved");
    // A touch clears the knob's outline (R114); the next key shows it where it was (O-14): Save again.
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [], "Save again");
    type_on(&mut ui, w, h, "road trip");
    assert_eq!(tap(&mut ui, done.0, done.1), [UiAction::SaveQueue("road trip".into())]);
    assert_eq!(ui.entry_text(), None);
    // Back while typing puts the keyboard away and saves nothing.
    press(&mut ui, &[UiKey::Next, UiKey::Enter]);
    assert!(ui.entry_text().is_some());
    type_on(&mut ui, w, h, "x");
    assert_eq!(press(&mut ui, &[UiKey::Back]), []);
    assert_eq!(ui.entry_text(), None);
    assert_eq!(press(&mut ui, &[UiKey::Back]), [UiAction::OpenNowPlaying]);
    // An empty queue has nothing to save.
    ui.set_media(&MediaView { queue: Vec::new(), ..view() });
    assert_eq!(header(&mut ui, w, h), [UiAction::OpenNowPlaying]);
}

/// R40: the library's tabs and rows, and every key of both layouts, at least 64 px each way at 800x480 and 1080p.
#[test]
fn keyboard_keys_at_least_64px() {
    for (w, h) in [(800u32, 480u32), (1920, 1080)] {
        let p = page(PageKind::Tall, w, h);
        let unit = p.w as f32 / 20.0;
        for layout in [Layout::Qwerty, Layout::Numeric, Layout::Symbols] {
            for c in Keyboard::new(layout, "", 1).caps() {
                assert!(f32::from(c.w) * unit >= 64.0 && p.tap >= 64.0, "{w}x{h} {layout:?} {:?}: {} x {} px", c.key, f32::from(c.w) * unit, p.tap);
            }
        }
        // And on screen: a sweep along each row of letters types each letter over at least 64 px.
        let mut ui = shell(w, h);
        ui.set_media(&view());
        ui.set_screen(Screen::Library);
        press(&mut ui, &[UiKey::Next, UiKey::Next, UiKey::Enter]); // Back, the search field
        let k = Keyboard::new(Layout::Qwerty, "", 1);
        for letters in ["qwertyuiop", "asdfghjkl", "zxcvbnm"] {
            let y = key_centre(w, h, &k, Key::Char(letters.chars().next().unwrap())).1;
            let mut typed = Vec::new();
            for x in (p.x..p.x + p.w).step_by(2) {
                let before = ui.entry_text().unwrap();
                tap(&mut ui, x, y);
                let after = ui.entry_text().unwrap_or_default();
                // N-1: the sweep over Shift steps it through one capital and caps lock: a letter counts in either case.
                typed.push(after.strip_prefix(&before).and_then(|s| s.chars().next()).map(|c| c.to_ascii_lowercase()).filter(|c| letters.contains(*c)));
                if after.len() > 200 {
                    let del = key_centre(w, h, &k, Key::Backspace);
                    (0..after.len()).for_each(|_| drop(tap(&mut ui, del.0, del.1)));
                }
            }
            let runs: Vec<(char, usize)> = typed.chunk_by(|a, b| a == b).filter_map(|r| Some((r[0]?, r.len() * 2))).collect();
            assert_eq!(runs.iter().map(|r| r.0).collect::<String>(), letters, "{w}x{h}");
            assert!(runs.iter().all(|r| r.1 >= 64), "{w}x{h}: {runs:?}");
        }
        // Down through the keys a half key left of f's middle (row 1 is offset half a key): r, f and c.
        let x = p.x + (7.5 * unit) as i32;
        let top = (p.y as f32 + p.h as f32 - p.tap * 4.0) as i32;
        let mut typed = Vec::new();
        for y in (top - 20..p.y + p.h).step_by(2) {
            let before = ui.entry_text().unwrap();
            tap(&mut ui, x, y);
            typed.push(ui.entry_text().unwrap_or_default().strip_prefix(&before).and_then(|s| s.chars().next()).map(|c| c.to_ascii_lowercase()).filter(|c| "rfc".contains(*c)));
        }
        let runs: Vec<(char, usize)> = typed.chunk_by(|a, b| a == b).filter_map(|r| Some((r[0]?, r.len() * 2))).collect();
        assert_eq!(runs.iter().map(|r| r.0).collect::<String>(), "rfc", "{w}x{h}");
        assert!(runs.iter().all(|r| r.1 >= 64), "{w}x{h}: {runs:?}");
        // Back, and the search field (it opens the keyboard: the page goes tall, so each tap starts afresh).
        let mut ui = shell(w, h);
        ui.set_media(&view());
        ui.set_screen(Screen::Library);
        let p = page(PageKind::Normal, w, h);
        let along: Vec<Vec<UiAction>> = (p.x..p.x + p.w).step_by(2).map(|x| tap(&mut ui, x, header_y(w, h))).collect();
        assert!(along.iter().filter(|a| a.first() == Some(&UiAction::OpenMedia)).count() * 2 >= 64, "Back");
        let field = (p.x..p.x + p.w).step_by(2).filter(|&x| {
            tap(&mut ui, x, header_y(w, h));
            let typing = ui.entry_text().is_some();
            press(&mut ui, if typing { &[UiKey::Back][..] } else { &[] }); // the keyboard away again
            typing
        });
        assert!(field.count() * 2 >= 128, "the search field");
    }
}

fn tagged_mp3(path: &Path, png_rgb: [u8; 3]) {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::*;
    use lofty::tag::{Tag, TagType};
    let mut v = Vec::new();
    for _ in 0..40 {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x44]);
        v.extend(frame);
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, v).unwrap();
    let mut png = Vec::new();
    let mut e = png::Encoder::new(&mut png, 64, 64);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(&png_rgb.repeat(64 * 64)).unwrap();
    let mut tag = Tag::new(TagType::Id3v2);
    tag.push_picture(Picture::unchecked(png).pic_type(PictureType::CoverFront).mime_type(MimeType::Png).build());
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

fn px(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    buf[i..i + 4].try_into().unwrap()
}

/// Draws until `f` holds of the frame, for up to 20 s: art comes from another thread.
fn until(ui: &mut Ui, w: u32, h: u32, f: impl Fn(&[u8]) -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if f(&draw(ui, w, h)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Task 24 on screen: an album row shows its art once fetched; Now Playing shows the playing file's.
#[test]
fn album_rows_and_now_playing_show_art() {
    let (w, h) = (800, 480);
    let root = std::env::temp_dir().join(format!("oneauto-ui-art-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    tagged_mp3(&root.join("A/1.mp3"), [0, 0, 255]);
    tagged_mp3(&root.join("B/1.mp3"), [255, 0, 0]);
    let entries = vec![song("A/1.mp3", "One", "Blue Band", "Blue", 1), song("B/1.mp3", "Two", "Red Band", "Red", 1)];
    let lib = Library::new(vec![("usb-1".into(), Arc::new(Index { entries }))]);
    let m = MediaView { sources: vec![source("usb-1", &root)], library: Some(Arc::new(lib)), ..Default::default() };
    let mut ui = shell(w, h);
    ui.set_media(&m);
    ui.set_screen(Screen::Library);
    way(&mut ui, w, h, 1); // Albums
    // The rows' thumbnails sit at the left of each row, in the first and second rows under the header.
    let p = page(PageKind::Normal, w, h);
    let thumb = |buf: &[u8], i: usize, c: [u8; 4]| (p.x as u32..p.x as u32 + 70).any(|x| px(buf, w, x, row_y(w, h, i) as u32) == c);
    assert!(until(&mut ui, w, h, |b| thumb(b, 0, [255, 0, 0, 255]) && thumb(b, 1, [0, 0, 255, 255])), "the albums' art in their rows");
    // Now Playing: the file's own picture, as the media thread gives none.
    let now = NowPlaying { title: "Two".into(), artist: "Red Band".into(), album: "Red".into(), format: String::new(), position_ms: 0, duration_ms: 1000, paused: false, shuffle: false, repeat: Repeat::Off, art: None };
    ui.set_media(&MediaView { now: Some(now), queue: vec![QItem { source: "usb-1".into(), rel: "B/1.mp3".into() }], current: 0, ..m.clone() });
    ui.set_screen(Screen::NowPlaying);
    // pages.slint's Now Playing (O-11): the art's square at the page's left, under the header, to the page's foot.
    let top = p.tap + p.gap;
    let size = (p.h as f32 - top).min(p.w as f32 * 0.4);
    let centre = |buf: &[u8]| px(buf, w, (p.x as f32 + size / 2.0) as u32, (p.y as f32 + top + size / 2.0) as u32);
    assert!(until(&mut ui, w, h, |b| centre(b) == [0, 0, 255, 255]), "Now Playing's art");
    let _ = std::fs::remove_dir_all(&root);
}

/// R161: Library › Playlists lists the saved playlists; one opens to Play and Delete, and Delete asks first (the knob
/// waiting on Keep); Delete it deletes and goes back to the list.
#[test]
fn playlists_listed_played_and_deleted_with_a_question() {
    let (w, h) = (800, 480);
    let mut ui = shell(w, h);
    ui.set_media(&MediaView { playlists: vec!["Road trip".into(), "Sunday".into()], ..view() });
    ui.set_screen(Screen::Library);
    let mid = page(PageKind::Normal, w, h).x + page(PageKind::Normal, w, h).w / 2;
    assert_eq!(way(&mut ui, w, h, 4), [], "Playlists");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 1)), [], "Sunday opens");
    let play = |n: &str| UiAction::Media(Cmd::PlayPlaylist(n.into()));
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [play("Sunday")], "Play");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 1)), [], "Delete only asks");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 1)), [], "Keep");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [play("Sunday")], "asked nothing: Play again");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 1)), [], "Delete asks");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [UiAction::Media(Cmd::DeletePlaylist("Sunday".into()))], "Delete it");
    // Back on the list: the media thread's next view has one playlist less.
    ui.set_media(&MediaView { playlists: vec!["Road trip".into()], ..view() });
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 1)), [], "one row left");
    assert_eq!(tap(&mut ui, mid, row_y(w, h, 0)), [], "Road trip opens");
    assert_eq!(press(&mut ui, &[UiKey::Back]), [], "back to the list");
    // The knob: Back, the search field, then the rows; Delete asks with the knob on Keep (Delete's row).
    assert_eq!(press(&mut ui, &[UiKey::Next; 3].iter().chain(&[UiKey::Enter]).copied().collect::<Vec<_>>()), [], "Road trip");
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [play("Road trip")], "the knob stays on the first row: Play");
    assert_eq!(press(&mut ui, &[UiKey::Next, UiKey::Enter]), [], "Delete asks");
    assert_eq!(press(&mut ui, &[UiKey::Enter]), [], "Keep: the knob waited there");
    assert_eq!(press(&mut ui, &[UiKey::Enter, UiKey::Prev, UiKey::Enter]), [UiAction::Media(Cmd::DeletePlaylist("Road trip".into()))]);
    // None saved: the list says how to make one.
    ui.set_media(&view());
    assert_eq!(column(&mut ui, w, h), []);
    assert_eq!(press(&mut ui, &[UiKey::Back, UiKey::Back]), [UiAction::OpenMedia], "the source's page, then Media");
}

/// A Wi-Fi password: every printable ASCII character is on one of the layouts (a capital with Shift), the symbols
/// layer two keys from the letters (123, then #+=) and every way back.
#[test]
fn every_printable_ascii_character_can_be_typed() {
    let at = |k: &Keyboard, key: Key| k.caps().iter().position(|c| c.key == key);
    for c in (b' '..=b'~').map(char::from) {
        let mut k = Keyboard::new(Layout::Qwerty, "", 8);
        let found = (0..3).any(|layer| {
            match layer {
                0 if c.is_ascii_uppercase() => drop(k.press(at(&k, Key::Shift).unwrap())),
                1 => drop(k.press(at(&k, Key::Layout).unwrap())),
                2 => drop(k.press(at(&k, Key::Symbols).unwrap())),
                _ => {}
            }
            let i = k.caps().iter().position(|cap| if c == ' ' { cap.key == Key::Space } else { cap.label == c.to_string() });
            i.is_some_and(|i| !k.press(i) && k.text() == c.to_string())
        });
        assert!(found, "{c:?} can't be typed");
    }
    let mut k = Keyboard::new(Layout::Qwerty, "", 8);
    let label = |k: &Keyboard, key: Key| at(k, key).map(|i| k.caps()[i].label.clone());
    assert_eq!((label(&k, Key::Layout).as_deref(), label(&k, Key::Symbols)), (Some("123"), None));
    k.press(at(&k, Key::Layout).unwrap());
    assert_eq!((label(&k, Key::Layout).as_deref(), label(&k, Key::Symbols).as_deref()), (Some("ABC"), Some("#+=")));
    k.press(at(&k, Key::Symbols).unwrap());
    assert_eq!((label(&k, Key::Layout).as_deref(), label(&k, Key::Symbols).as_deref()), (Some("ABC"), Some("123")));
    assert!(k.caps().iter().any(|c| c.label == "\\") && k.caps().iter().all(|c| c.label != "q"), "the symbols");
    k.press(at(&k, Key::Symbols).unwrap());
    assert!(k.caps().iter().any(|c| c.label == "7"), "123: the digits again");
    k.press(at(&k, Key::Symbols).unwrap());
    k.press(at(&k, Key::Layout).unwrap());
    assert!(k.caps().iter().any(|c| c.label == "q"), "ABC from the symbols: the letters");
    // The knob stays on the key it switched layers with.
    let mut k = Keyboard::new(Layout::Numeric, "", 8);
    for arrow in [UiKey::Down; 5].into_iter().chain([UiKey::Left; 4]).chain([UiKey::Right]) {
        k.arrow(arrow); // the bottom row, its left end (ABC), then #+=
    }
    assert_eq!(k.focus().map(|f| k.caps()[f].key), Some(Key::Symbols));
    k.press(k.focus().unwrap());
    assert_eq!(k.focus().map(|f| k.caps()[f].key), Some(Key::Symbols));
}

/// The colour `rgb` as the UI draws it (B, G, R, A), counted over the frame.
fn count(buf: &[u8], rgb: [u8; 3]) -> usize {
    buf.as_chunks::<4>().0.iter().filter(|p| **p == [rgb[2], rgb[1], rgb[0], 255]).count()
}

/// Local music's art where Android Auto's shows: Home's Now Playing card, and the side beside the projection (Split).
#[test]
fn local_art_on_home_and_beside_the_projection() {
    let (w, h) = (800, 480);
    let root = std::env::temp_dir().join(format!("oneauto-ui-local-art-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    tagged_mp3(&root.join("B/1.mp3"), [255, 0, 0]);
    let now = NowPlaying { title: "Two".into(), artist: "Red Band".into(), album: "Red".into(), format: String::new(), position_ms: 0, duration_ms: 1000, paused: false, shuffle: false, repeat: Repeat::Off, art: None };
    let m = MediaView { sources: vec![source("usb-1", &root)], now: Some(now), queue: vec![QItem { source: "usb-1".into(), rel: "B/1.mp3".into() }], ..Default::default() };
    let mut ui = shell(w, h);
    ui.set_media(&m);
    ui.set_screen(Screen::Home);
    // The card's square is about 41 px at 800x480 with the progress row (pages.slint's `art`).
    assert!(until(&mut ui, w, h, |b| count(b, [255, 0, 0]) > 1000), "Home's card shows the file's art");
    ui.set_phone(true);
    ui.set_screen(Screen::Projection);
    ui.set_layout(Some(oneauto::display::geometry::ProjectionLayout::new(oneauto::display::geometry::LayoutMode::Split, (w, h))));
    assert!(until(&mut ui, w, h, |b| count(b, [255, 0, 0]) > 500), "the side shows it beside the video");
    let _ = std::fs::remove_dir_all(&root);
}

/// R40, O-11: a source's page's ways in at least 64 px each way in both themes at 800x480 (the narrowest) and at 1080p,
/// by the frames their taps draw; the playlist's rows and the search field by what they do.
#[test]
fn library_targets_at_least_64px() {
    for (theme, w, h) in [("oneauto", 800u32, 480u32), ("race", 800, 480), ("oneauto", 1920, 1080)] {
        let settings = oneauto::settings::Settings { core: if theme == "race" { "race" } else { "main" }.into(), scheme: if theme == "race" { "race" } else { "amber" }.into(), ..Default::default() };
        let mut ui = shell(w, h);
        ui.set_settings(&settings, false);
        ui.set_media(&MediaView { playlists: vec!["Road trip".into()], ..view() });
        ui.set_screen(Screen::Library);
        let p = page(PageKind::Normal, w, h);
        let frame = |ui: &mut Ui, x: i32, y: i32| {
            tap(ui, x, y);
            draw(ui, w, h)
        };
        let page_frame = draw(&mut ui, w, h);
        // Each way's list (Folders excepted: it asks the display thread for Browse), then a sweep across and down each
        // tile: the taps that draw its list, Back after each to the source's page.
        let lists: Vec<Vec<u8>> = (0..WAYS - 1)
            .map(|i| {
                let (x, y) = tile(w, h, i, WAYS, 0);
                let f = frame(&mut ui, x, y);
                press(&mut ui, &[UiKey::Back]);
                f
            })
            .collect();
        assert!(draw(&mut ui, w, h) == page_frame, "Back: the source's page again");
        for (i, list) in lists.iter().enumerate() {
            let (cx, cy) = tile(w, h, i, WAYS, 0);
            let mut run = |at: &mut dyn Iterator<Item = (i32, i32)>| {
                let mut n = 0;
                for (x, y) in at {
                    let f = frame(&mut ui, x, y);
                    n += if f == *list { 4 } else { 0 };
                    if f != page_frame {
                        press(&mut ui, &[UiKey::Back]); // the list or the keyboard away
                    }
                }
                n
            };
            let wide = run(&mut (cx - 300..cx + 300).step_by(4).map(|x| (x, cy)));
            let tall = run(&mut (cy - 200..cy + 200).step_by(4).map(|y| (cx, y)));
            assert!(wide >= 64 && tall >= 64, "{theme} {w}x{h}: way {i} is {wide} x {tall} px");
        }
        // The playlist's page: Play and Delete, then Delete it and Keep, each a row of Theme.tap.
        let (x, y) = tile(w, h, 4, WAYS, 0);
        frame(&mut ui, x, y);
        tap(&mut ui, p.x + p.w / 2, row_y(w, h, 0));
        let ys: Vec<i32> = (p.y..p.y + p.h).step_by(2).collect();
        let hits: Vec<Option<UiAction>> = ys.iter().map(|&y| tap(&mut ui, p.x + p.w / 2, y).into_iter().next()).collect();
        let play: usize = hits.iter().filter(|a| **a == Some(UiAction::Media(Cmd::PlayPlaylist("Road trip".into())))).count() * 2;
        assert!(play >= 64, "{theme} {w}x{h}: Play is {play} px");
        // The search field brings the keyboard up over its whole width.
        let after_back = p.x + (p.w as f32 * 0.17 + p.gap) as i32;
        let field = (after_back..p.x + p.w).step_by(2).filter(|&x| {
            tap(&mut ui, x, header_y(w, h));
            let up = ui.entry_text().is_some();
            if up {
                ui.input(UiInput::Key(UiKey::Back)); // the keyboard away; the field stays
            }
            up
        });
        assert!(field.count() * 2 >= 64 * 2, "{theme} {w}x{h}: the search field");
    }
}

/// R114 on the new screens: the knob's line is the page's controls, the list's rows, then the rail and the bottom bar,
/// and each stop shows its outline (every turn of the knob, Next, draws a new frame, to the line's end).
#[test]
fn the_knob_walks_the_new_screens() {
    let (w, h) = (800, 480);
    let lists = MediaView { playlists: vec!["Road trip".into(), "Sunday".into()], queue: vec![item("Bjork/Debut/1.mp3")], ..view() };
    // (screen, taps to get there, stops: the page's controls and rows, then the rail's 7 and the bar's 4)
    let mid = page(PageKind::Normal, w, h).x + page(PageKind::Normal, w, h).w / 2;
    // The source's page has Continue (the queue's file is on it) and the six ways in.
    let playlists = tile(w, h, 1 + 4, 1 + WAYS, 1);
    #[allow(clippy::type_complexity)] // a test's table of cases
    let cases: [(&str, Screen, Vec<(i32, i32)>, usize); 6] = [
        ("Media", Screen::Media, vec![], 1 + 2 + 11),
        ("Queue", Screen::Queue, vec![], 2 + 1 + 11),
        ("the source's page", Screen::Library, vec![], 2 + 7 + 11),
        ("Playlists", Screen::Library, vec![playlists], 2 + 2 + 11),
        ("a playlist", Screen::Library, vec![playlists, (mid, row_y(w, h, 0))], 2 + 2 + 11),
        ("its question", Screen::Library, vec![playlists, (mid, row_y(w, h, 0)), (mid, row_y(w, h, 1))], 2 + 2 + 11),
    ];
    for (name, screen, taps, stops) in cases {
        let mut ui = shell(w, h);
        ui.set_media(&lists);
        ui.set_screen(screen);
        for (x, y) in taps {
            assert_eq!(tap(&mut ui, x, y), [], "{name}");
        }
        let mut frames = vec![draw(&mut ui, w, h)];
        loop {
            ui.input(UiInput::Key(UiKey::Next));
            let now = draw(&mut ui, w, h);
            if now == *frames.last().unwrap() {
                break;
            }
            assert!(!frames.contains(&now), "{name}: stop {} draws stop {:?}'s frame", frames.len(), frames.iter().position(|f| *f == now));
            frames.push(now);
            assert!(frames.len() < 60, "{name}: the line never ends");
        }
        assert_eq!(frames.len() - 1, stops, "{name}: the stops");
    }
}
