// SPDX-License-Identifier: GPL-3.0-or-later
//! The library screens (Task 23) and search (Task 25): what each lists, made from `media::library::Library` a row at
//! a time. Slint's ListView asks only for the rows in view, so the Songs list of a 50,000-song library makes about a
//! screenful of rows, never 50,000 (`LibRows`). Artist, album, song and video rows show their art, fetched by `Arts`
//! off this thread. O-11: a source's page lists only what that source holds (`held`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use slint::{Model, ModelNotify, ModelTracker};

use super::MediaRow;
use crate::media::MEDIA_DIR;
use crate::media::art::{Cache, Job, Loader, Lru, ROW_PX};
use crate::media::browse::Kind;
use crate::media::library::{AlbumKey, Hit, Library, Ref};
use crate::media::queue::QItem;
use crate::media::sources::Source;

/// What the Library screen shows: a source's own page (O-11: Continue, the library's ways in, Folders), a way in
/// (Artists, Albums, Songs, Videos, Playlists), an artist's albums, an album's songs, a saved playlist's page (R161),
/// or search results for a query.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Home,
    Artists,
    Albums,
    Songs,
    Videos,
    Playlists,
    Artist(String),
    Album(AlbumKey),
    Playlist(String),
    Search(String),
    /// g-batch: the files played last on this source, newest first (the media thread's history, not the library).
    Recent,
}

impl Place {
    /// The tab, for a tab: 0 to 4.
    pub fn tab(&self) -> Option<usize> {
        [Place::Artists, Place::Albums, Place::Songs, Place::Videos, Place::Playlists].iter().position(|p| p == self)
    }
}

/// The most search results listed.
pub const HITS: usize = 200;
/// A song tapped in a long list plays with the ones after it, this many in all: a queue, not the whole library.
pub const WINDOW: usize = 500;
/// The album art cache on the data partition (the rows' 128 px thumbnails): this many bytes at most, the oldest dropped first.
const ART_CACHE: u64 = 8 << 20;

/// What a tap on a library row does: show another place, or play.
#[derive(Debug, PartialEq)]
pub enum Go {
    To(Place),
    Play(Vec<QItem>, usize),
}

enum List {
    /// Into `artists`.
    Artists(Vec<usize>),
    /// Into `albums`; `artist` says whether the rows name each album's artist.
    Albums { albums: Vec<usize>, artist: bool },
    Album(Vec<Ref>),
    Songs(Vec<Ref>),
    Videos(Vec<Ref>),
    Hits(Vec<Found>),
}

/// g-batch: a search result's row: a kind's heading (Artists, Albums, Songs, Videos), or a hit under it.
enum Found {
    Head(&'static str),
    Hit(Hit),
}

/// The kinds in `grouped`'s order, and their headings.
const KINDS: [&str; 4] = ["Artists", "Albums", "Songs", "Videos"];

fn kind(lib: &Library, h: &Hit) -> usize {
    match *h {
        Hit::Artist(_) => 0,
        Hit::Album(_) => 1,
        Hit::Song(r) if lib.entry(r).1.kind == Kind::Video => 3,
        Hit::Song(_) => 2,
    }
}

/// g-batch: the grouped hits with a heading row before each kind's first.
fn headed(lib: &Library, hits: Vec<Hit>) -> Vec<Found> {
    let mut out = Vec::with_capacity(hits.len() + KINDS.len());
    for h in hits {
        let k = kind(lib, &h);
        if !matches!(out.last(), Some(Found::Hit(last)) if kind(lib, last) == k) {
            out.push(Found::Head(KINDS[k]));
        }
        out.push(Found::Hit(h));
    }
    out
}

/// O-11: what a source holds in the library (`None`: every source): its artists and albums (places in the library's
/// lists), its songs and videos, in the library's order. A source not scanned yet holds nothing.
pub struct Held {
    pub artists: Vec<usize>,
    pub albums: Vec<usize>,
    pub songs: Vec<Ref>,
    pub videos: Vec<Ref>,
}

/// Whether `r` is in the source `scope` (`Some(None)`: a source the library hasn't scanned).
fn mine(scope: Option<Option<u16>>, r: Ref) -> bool {
    scope.is_none_or(|s| s == Some(r.src))
}

pub fn held(lib: &Library, scope: Option<&str>) -> Held {
    let scope = scope.map(|id| lib.source(id));
    let albums: Vec<usize> = (0..lib.albums().len()).filter(|&a| lib.albums()[a].songs.iter().any(|&r| mine(scope, r))).collect();
    let names: HashSet<&str> = albums.iter().map(|&a| lib.albums()[a].key.artist.as_str()).collect();
    let artists = (0..lib.artists().len()).filter(|&i| names.contains(lib.artists()[i].as_str())).collect();
    let keep = |refs: &[Ref]| refs.iter().copied().filter(|&r| mine(scope, r)).collect();
    Held { artists, albums, songs: keep(lib.songs()), videos: keep(lib.videos()) }
}

/// A library list as a Slint model: each row made when Slint asks for it.
pub struct LibRows {
    lib: Arc<Library>,
    list: List,
    sources: Vec<Source>,
    arts: Rc<RefCell<Arts>>,
    notify: ModelNotify,
    /// Rows made so far, for the test that shows the model is lazy.
    pub(crate) made: Cell<usize>,
}

impl LibRows {
    /// The rows of `place` in the source `scope` (`None`: every source), its title, and the text it shows with none.
    pub fn new(lib: Arc<Library>, place: &Place, scope: Option<&str>, sources: Vec<Source>, arts: Rc<RefCell<Arts>>) -> (Rc<LibRows>, String, &'static str) {
        let unknown = |s: &str, none: &str| if s.is_empty() { none.to_string() } else { s.to_string() };
        let src = scope.map(|id| lib.source(id));
        let in_scope = |a: &usize| lib.albums()[*a].songs.iter().any(|&r| mine(src, r));
        let (list, title, empty) = match place {
            Place::Artists => (List::Artists(held(&lib, scope).artists), "Artists".into(), "No music here yet. It fills in as the drive is read."),
            Place::Albums => (List::Albums { albums: held(&lib, scope).albums, artist: true }, "Albums".into(), "No albums here yet."),
            Place::Songs => (List::Songs(held(&lib, scope).songs), "Songs".into(), "No music here yet. It fills in as the drive is read."),
            Place::Videos => (List::Videos(held(&lib, scope).videos), "Videos".into(), "No videos here."),
            Place::Artist(a) => (List::Albums { albums: lib.albums_of(a).into_iter().filter(in_scope).collect(), artist: false }, unknown(a, "Unknown artist"), "No albums."),
            Place::Album(k) => match lib.album(k) {
                Some(i) => (List::Album(lib.albums()[i].songs.iter().copied().filter(|&r| mine(src, r)).collect()), unknown(&k.album, "Unknown album"), "No songs."),
                None => (List::Hits(Vec::new()), unknown(&k.album, "Unknown album"), "This album is no longer in the library."),
            },
            Place::Search(q) if q.trim().is_empty() => (List::Hits(Vec::new()), String::new(), "Type an artist, album, song or video."),
            Place::Search(q) => (List::Hits(headed(&lib, grouped(&lib, q, src))), String::new(), "Nothing found."),
            // The saved playlists and the files played come from the media thread, not the library (ui::playlist_rows);
            // a source's page is its tiles (ui::hub_tiles).
            Place::Home | Place::Playlists | Place::Playlist(_) | Place::Recent => (List::Hits(Vec::new()), String::new(), ""),
        };
        (Rc::new(LibRows { lib, list, sources, arts, notify: ModelNotify::default(), made: Cell::new(0) }), title, empty)
    }

    /// What a tap on row `i` does.
    pub fn go(&self, i: usize) -> Option<Go> {
        let lib = &self.lib;
        let window = |refs: &[Ref]| Go::Play(refs.iter().skip(i).take(WINDOW).map(|&r| lib.item(r)).collect(), 0);
        Some(match &self.list {
            List::Artists(artists) => Go::To(Place::Artist(lib.artists()[*artists.get(i)?].clone())),
            List::Albums { albums, .. } => Go::To(Place::Album(lib.albums()[*albums.get(i)?].key.clone())),
            List::Album(songs) => {
                (i < songs.len()).then_some(())?;
                Go::Play(songs.iter().map(|&r| lib.item(r)).collect(), i)
            }
            List::Songs(refs) | List::Videos(refs) => (i < refs.len()).then(|| window(refs))?,
            List::Hits(hits) => match *hits.get(i)? {
                Found::Head(_) => return None,
                Found::Hit(Hit::Artist(a)) => Go::To(Place::Artist(lib.artists()[a].clone())),
                Found::Hit(Hit::Album(a)) => Go::To(Place::Album(lib.albums()[a].key.clone())),
                Found::Hit(Hit::Song(r)) => Go::Play(vec![lib.item(r)], 0),
            },
        })
    }

    /// Art arrived for these rows: Slint draws them again.
    pub fn changed(&self, rows: &[usize]) {
        rows.iter().filter(|&&r| r < self.row_count()).for_each(|&r| self.notify.row_changed(r));
    }

    /// A file's art for row `row` (its own picture, or its folder's), once fetched.
    fn art(&self, row: usize, r: Option<&Ref>) -> slint::Image {
        let art = r.and_then(|&r| {
            let (source, e) = self.lib.entry(r);
            let root = self.sources.iter().find(|s| s.id == source)?.root.clone();
            self.arts.borrow_mut().row(Job { source: source.to_string(), root, rel: e.rel.clone(), px: ROW_PX }, row)
        });
        art.unwrap_or_default()
    }

    fn song(&self, row: usize, r: Ref, note: String) -> MediaRow {
        let e = self.lib.entry(r).1;
        let name = e.tags.title.clone().unwrap_or_else(|| e.rel.file_name().map(super::display_name).unwrap_or_default());
        MediaRow { text: name.into(), note: note.into(), thumb: true, art: self.art(row, Some(&r)), ..Default::default() }
    }

    fn album(&self, row: usize, a: usize, artist: bool) -> MediaRow {
        let album = &self.lib.albums()[a];
        let name = if album.key.album.is_empty() { "Unknown album" } else { &album.key.album };
        let text = if artist && !album.key.artist.is_empty() { format!("{name} · {}", album.key.artist) } else { name.to_string() };
        MediaRow { text: text.into(), folder: true, thumb: true, art: self.art(row, album.songs.first()), ..Default::default() }
    }

    /// An artist, with their first album's art.
    fn artist(&self, row: usize, a: usize) -> MediaRow {
        let name = &self.lib.artists()[a];
        let first = self.lib.albums_of(name).first().and_then(|&b| self.lib.albums()[b].songs.first().copied());
        let text = if name.is_empty() { "Unknown artist" } else { name };
        MediaRow { text: text.into(), folder: true, thumb: true, art: self.art(row, first.as_ref()), ..Default::default() }
    }
}

/// O-11: search results in `src` (`None`: every source), grouped by kind: artists, albums, songs, then videos; at most
/// `HITS`. Asked for four times as many, so a source's own still fill the list after the others are left out.
fn grouped(lib: &Library, q: &str, src: Option<Option<u16>>) -> Vec<Hit> {
    let artists: HashSet<&str> = match src {
        Some(_) => lib.albums().iter().filter(|a| a.songs.iter().any(|&r| mine(src, r))).map(|a| a.key.artist.as_str()).collect(),
        None => HashSet::new(),
    };
    let mut hits: Vec<Hit> = lib
        .search(q, HITS * 4)
        .into_iter()
        .filter(|h| match *h {
            Hit::Artist(a) => src.is_none() || artists.contains(lib.artists()[a].as_str()),
            Hit::Album(a) => lib.albums()[a].songs.iter().any(|&r| mine(src, r)),
            Hit::Song(r) => mine(src, r),
        })
        .collect();
    hits.sort_by_key(|h| kind(lib, h)); // stable: each kind keeps the search's order
    hits.truncate(HITS);
    hits
}

fn duration(ms: Option<u64>) -> String {
    ms.map(|ms| super::clock(ms / 1000)).unwrap_or_default()
}

impl Model for LibRows {
    type Data = MediaRow;

    fn row_count(&self) -> usize {
        match &self.list {
            List::Artists(a) => a.len(),
            List::Albums { albums, .. } => albums.len(),
            List::Album(refs) | List::Songs(refs) | List::Videos(refs) => refs.len(),
            List::Hits(h) => h.len(),
        }
    }

    fn row_data(&self, i: usize) -> Option<MediaRow> {
        (i < self.row_count()).then_some(())?;
        self.made.set(self.made.get() + 1);
        let lib = &self.lib;
        Some(match &self.list {
            List::Artists(artists) => self.artist(i, artists[i]),
            List::Albums { albums, artist } => self.album(i, albums[i], *artist),
            List::Album(refs) | List::Videos(refs) => self.song(i, refs[i], duration(lib.entry(refs[i]).1.tags.duration_ms)),
            List::Songs(refs) => self.song(i, refs[i], lib.entry(refs[i]).1.tags.artist.clone().unwrap_or_default()),
            // Grouped by kind (`grouped`) under headings (`headed`); a song names its artist.
            List::Hits(hits) => match hits[i] {
                Found::Head(name) => MediaRow { text: name.into(), info: true, small: true, ..Default::default() },
                Found::Hit(Hit::Artist(a)) => MediaRow { folder: false, ..self.artist(i, a) },
                Found::Hit(Hit::Album(a)) => MediaRow { folder: false, ..self.album(i, a, true) },
                Found::Hit(Hit::Song(r)) if lib.entry(r).1.kind == Kind::Video => self.song(i, r, duration(lib.entry(r).1.tags.duration_ms)),
                Found::Hit(Hit::Song(r)) => self.song(i, r, lib.entry(r).1.tags.artist.clone().unwrap_or_default()),
            },
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

/// Album art for the screens: a picture once fetched stays in RAM (the 32 last used, R156), and the fetching is done
/// by `media::art::Loader`'s thread, started at the first picture asked for (Tier 3).
pub struct Arts {
    cache_dir: PathBuf,
    loader: Option<Loader>,
    shown: Lru<Job, Option<slint::Image>>,
    /// Asked for and not back yet, with the rows (of the list then shown) waiting for each.
    waiting: Vec<(Job, Vec<usize>)>,
}

impl Default for Arts {
    fn default() -> Self {
        Arts { cache_dir: PathBuf::from(MEDIA_DIR).join("art"), loader: None, shown: Lru::new(32), waiting: Vec::new() }
    }
}

impl Arts {
    /// The picture for `job` if it has been fetched; otherwise asked for, for `row`.
    pub fn row(&mut self, job: Job, row: usize) -> Option<slint::Image> {
        if let Some(image) = self.shown.get(&job) {
            return image.clone();
        }
        match self.waiting.iter_mut().find(|w| w.0 == job) {
            Some(w) if !w.1.contains(&row) => w.1.push(row),
            Some(_) => {}
            None => {
                let dir = self.cache_dir.clone();
                self.loader.get_or_insert_with(|| Loader::new(Cache::new(dir, ART_CACHE))).want(job.clone());
                self.waiting.push((job, vec![row]));
            }
        }
        None
    }

    /// A new list is shown: rows waiting are no longer its rows (their pictures still come, and are kept).
    pub fn new_list(&mut self) {
        self.waiting.iter_mut().for_each(|w| w.1.clear());
    }

    /// The pictures fetched since the last call, kept; the jobs that came back, each with the rows waiting for it.
    pub fn take(&mut self) -> Vec<(Job, Vec<usize>)> {
        let Some(loader) = self.loader.as_mut() else { return Vec::new() };
        let mut back = Vec::new();
        for (job, art) in loader.take() {
            self.shown.put(job.clone(), art.as_ref().and_then(super::art_image));
            let rows = self.waiting.iter().position(|w| w.0 == job).map(|i| self.waiting.swap_remove(i).1).unwrap_or_default();
            back.push((job, rows));
        }
        back
    }

    /// The picture for `job`, if fetched (Now Playing's); asked for otherwise.
    pub fn now(&mut self, job: Job) -> Option<slint::Image> {
        self.row(job, usize::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::browse::Kind;
    use crate::media::library::{Entry, Index};
    use crate::media::tags::Tags;
    use crate::ui::{MediaView, Screen, Ui, UiInput, UiKey};

    /// O-11: a source's page lists only its own files, and counts them so; search keeps to it, grouped by kind.
    #[test]
    fn a_source_lists_its_own_and_search_groups_by_kind() {
        let e = |rel: &str, artist: &str, album: &str, kind| Entry { rel: rel.into(), size: 1, mtime: 0, kind, tags: Tags { title: Some(rel.into()), artist: Some(artist.into()), album: Some(album.into()), ..Tags::default() } };
        let card = Index { entries: vec![e("Road film.mkv", "", "", Kind::Video), e("Road A.mp3", "Road Band", "Road Album", Kind::Audio)] };
        let usb = Index { entries: vec![e("Road B.mp3", "Other", "Other Album", Kind::Audio)] };
        let lib = Library::new(vec![("card".into(), Arc::new(card)), ("usb".into(), Arc::new(usb))]);
        let count = |h: Held| (h.artists.len(), h.albums.len(), h.songs.len(), h.videos.len());
        assert_eq!(count(held(&lib, Some("usb"))), (1, 1, 1, 0));
        assert_eq!(count(held(&lib, Some("card"))), (1, 1, 1, 1));
        assert_eq!(count(held(&lib, None)), (2, 2, 2, 1), "every source");
        assert_eq!(count(held(&lib, Some("usb-gone"))), (0, 0, 0, 0), "a source not scanned holds nothing");
        let kind = |h: &Hit| match *h {
            Hit::Artist(_) => "artist",
            Hit::Album(_) => "album",
            Hit::Song(r) if lib.entry(r).1.kind == Kind::Video => "video",
            Hit::Song(_) => "song",
        };
        let hits = grouped(&lib, "road", Some(lib.source("card")));
        assert_eq!(hits.iter().map(kind).collect::<Vec<_>>(), ["artist", "album", "song", "video"], "grouped by kind");
        let hits = grouped(&lib, "road", Some(lib.source("usb")));
        assert_eq!(hits.iter().map(|h| (kind(h), lib.item(match h { Hit::Song(r) => *r, _ => unreachable!() }).rel)).collect::<Vec<_>>(), [("song", "Road B.mp3".into())], "the stick's own");
        assert_eq!(grouped(&lib, "road", None).len(), 5, "every source");
        // g-batch: each kind under its heading; a heading's tap does nothing.
        let heads: Vec<&str> = headed(&lib, grouped(&lib, "road", Some(lib.source("card")))).iter().map(|f| if let Found::Head(h) = f { *h } else { "-" }).collect();
        assert_eq!(heads, ["Artists", "-", "Albums", "-", "Songs", "-", "Videos", "-"]);
    }

    /// Tier 3: a UI, its Home and Media screens and a source's page (tiles) start no art thread; the first list with
    /// covers shown does.
    #[test]
    fn no_art_loader_until_an_album_is_shown() {
        let song = Entry { rel: "A/1.mp3".into(), size: 1, mtime: 0, kind: Kind::Audio, tags: Tags { album: Some("A".into()), ..Tags::default() } };
        let lib = Library::new(vec![("internal".into(), Arc::new(Index { entries: vec![song] }))]);
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false); // the pages are drawn (their rows asked for) only once the shell shows
        let mut buf = vec![0u8; 800 * 480 * 4];
        let source = crate::media::sources::Source { id: "internal".into(), root: "/nonexistent".into(), name: "Card".into(), bytes: 0, removable: false };
        ui.set_media(&MediaView { library: Some(Arc::new(lib)), sources: vec![source], ..MediaView::default() });
        for screen in [Screen::Home, Screen::Media, Screen::Library] {
            ui.set_screen(screen);
            ui.render_into(&mut buf);
        }
        assert!(ui.arts.borrow().loader.is_none(), "no loader before any art is wanted");
        ui.go(Place::Albums);
        ui.render_into(&mut buf);
        assert!(ui.arts.borrow().loader.is_some(), "the album row asked for its art");
    }

    /// Task 23: 50,000 songs on the Songs list, and Slint asks for the rows in view (and a few around them), not 50,000;
    /// the keys' focus 50 rows down makes the rows then in view.
    #[test]
    fn songs_tab_makes_only_the_rows_in_view() {
        let song = |i: usize| Entry { rel: format!("{i:05}.mp3").into(), size: 1, mtime: 0, kind: Kind::Audio, tags: Tags { title: Some(format!("Song {i:05}")), ..Tags::default() } };
        let lib = Library::new(vec![("internal".into(), Arc::new(Index { entries: (0..50_000).map(song).collect() }))]);
        let mut ui = Ui::new(800, 480);
        ui.load_shell(false); // the knob moves only once the shell shows
        ui.set_media(&MediaView { library: Some(Arc::new(lib)), ..MediaView::default() });
        ui.set_screen(Screen::Library);
        ui.go(Place::Songs);
        let mut buf = vec![0u8; 800 * 480 * 4];
        assert!(ui.render_into(&mut buf));
        let rows = ui.lib_rows.clone().expect("the Songs list");
        assert_eq!(rows.row_count(), 50_000);
        let first = rows.made.get();
        assert!((4..=40).contains(&first), "{first} rows made for a screen of 4");
        for _ in 0..53 {
            ui.input(UiInput::Key(UiKey::Next)); // Back, the search field, then 50 rows down, turned through
        }
        ui.render_into(&mut buf);
        let more = rows.made.get() - first;
        assert!((4..=40).contains(&more), "{more} rows made jumping 50 rows down: those now in view");
    }
}
