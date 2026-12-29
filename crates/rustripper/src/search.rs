//! Looks for a text in the names and the content of all files. Other threads do the work, and the results arrive file by file.

use std::collections::HashMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};

use regex::{Regex, RegexBuilder};
use ripper_core::project::{FileKind, Project};

/// More results do not help anybody, but need much memory.
pub const MAX_PLACES: usize = 20_000;
/// How many bytes of texts are kept for the next search. Programs for 32 bits have less memory.
const MAX_KEPT: usize = if cfg!(target_pointer_width = "64") { 512 << 20 } else { 96 << 20 };
/// How many letters are shown before and after a place
const BEFORE: usize = 32;
const AFTER: usize = 220;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub is_case_sensitive: bool,
    pub is_whole_word: bool,
    pub is_regex: bool,
}

/// A place in the content of a file
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub line: usize,
    /// The bytes in the line
    pub range: Range<usize>,
    /// The part of the line around the place
    pub preview: String,
    /// The bytes of the place in the preview
    pub marked: Range<usize>,
}

/// What was found in a file. The places in its name arrive before those in its content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub file: usize,
    pub name: Vec<Range<usize>>,
    pub places: Vec<Place>,
}

/// The files which are searched
pub trait Library: Send + Sync + 'static {
    fn count(&self) -> usize;
    fn path(&self, file: usize) -> &str;
    fn kind(&self, file: usize) -> FileKind;
    /// The content as it is shown, or nothing if it is not a text
    fn text(&self, file: usize) -> Option<String>;
}

impl Library for Project {
    fn count(&self) -> usize {
        self.files.len()
    }

    fn path(&self, file: usize) -> &str {
        &self.files[file].path
    }

    fn kind(&self, file: usize) -> FileKind {
        self.files[file].kind
    }

    fn text(&self, file: usize) -> Option<String> {
        crate::viewer::source(self, file).ok()?.ok()
    }
}

/// The name of a file without its folders
pub fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// When the content of a file is searched, or nothing if it is never a text. Meshes are mostly long lines of numbers.
fn order(kind: FileKind) -> Option<u8> {
    match kind {
        FileKind::Texture | FileKind::Audio | FileKind::Video | FileKind::Font | FileKind::Assembly => None,
        FileKind::Script => Some(0),
        FileKind::Text | FileKind::Shader | FileKind::Settings | FileKind::Project => Some(1),
        FileKind::Prefab | FileKind::Asset | FileKind::Material => Some(2),
        FileKind::Scene | FileKind::Sprite => Some(3),
        FileKind::Mesh => Some(4),
    }
}

/// Each thread needs its own copy, because they wait for each other when they share one.
#[derive(Clone)]
pub struct Pattern(Regex);

impl Pattern {
    pub fn new(query: &Query) -> Result<Self, String> {
        // `^` and `$` are the ends of lines, with every kind of line ends.
        let build = |text: &str| RegexBuilder::new(text).case_insensitive(!query.is_case_sensitive).multi_line(true).crlf(true).build();
        let text = if query.is_regex { query.text.clone() } else { regex::escape(&query.text) };
        // The message about a mistake must not mention what is added below.
        let regex = build(&text).map_err(|error| reason(&error))?;
        let regex = if query.is_whole_word {
            // Unlike `\b`, these also work for words which start or end with other characters.
            build(&format!(r"\b{{start-half}}(?:{text})\b{{end-half}}")).map_err(|error| reason(&error))?
        } else {
            regex
        };
        Ok(Self(regex))
    }

    /// The places in a line. Expressions such as `a*` also fit between all letters, which nobody looks for.
    fn ranges<'a>(&'a self, line: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.0.find_iter(line).map(|found| found.range()).filter(|range| !range.is_empty())
    }

    /// The places in a text, which has the same lines as in the viewer. Looking for the next place in the whole text is much
    /// faster than looking into each line. Such a place can go over the end of a line, so its line is searched again.
    fn places(&self, text: &str, limit: usize) -> Vec<Place> {
        let mut places = Vec::new();
        let (mut start, mut number) = (0, 0);
        while start < text.len() && places.len() < limit {
            let Some(next) = self.0.find_at(text, start) else { break };
            let skipped = &text[start..next.start()];
            number += skipped.matches('\n').count();
            start += skipped.rfind('\n').map_or(0, |end| end + 1);
            let line = text[start..].split('\n').next().unwrap_or_default();
            let content = line.strip_suffix('\r').unwrap_or(line);
            places.extend(self.ranges(content).map(|range| place(number, content, range)));
            start += line.len() + 1;
            number += 1;
        }
        places.truncate(limit);
        places
    }
}

/// The last line of a message says what is wrong. Those before show the expression, which is still in the field.
fn reason(error: &regex::Error) -> String {
    let text = error.to_string();
    let last = text.lines().last().unwrap_or_default();
    last.strip_prefix("error: ").unwrap_or(last).to_owned()
}

fn place(line: usize, text: &str, range: Range<usize>) -> Place {
    let first = text.len() - text.trim_start().len();
    let before = text[..range.start].char_indices().rev().take(BEFORE).last().map_or(range.start, |(index, _)| index);
    // The spaces at the start of a line are only shown if nothing else was found.
    let start = if range.end > first { before.max(first) } else { range.start };
    let after = |from: usize| text[from..].char_indices().nth(AFTER).map_or(text.len(), |(index, _)| from + index);
    let marked_start = range.start.max(start);
    let marked_end = range.end.min(after(marked_start));
    let end = after(marked_end);
    let mut preview = String::new();
    if start > first {
        preview.push('…');
    }
    let moved = preview.len();
    preview.push_str(&text[start..end]);
    if end < text.len() {
        preview.push('…');
    }
    Place { line, range: range.clone(), preview, marked: marked_start - start + moved..marked_end - start + moved }
}

/// The texts of files, because creating the code of all scripts takes much longer than searching in it.
#[derive(Default)]
pub struct Texts(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    texts: HashMap<usize, Option<Arc<String>>>,
    size: usize,
}

impl Texts {
    fn get(&self, library: &impl Library, file: usize) -> Option<Arc<String>> {
        let kept = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let known = kept().texts.get(&file).cloned();
        if let Some(known) = known {
            return known;
        }
        // A file which cannot be read must not end the search.
        let text = catch_unwind(AssertUnwindSafe(|| library.text(file))).ok().flatten().map(Arc::new);
        let size = text.as_ref().map_or(0, |text| text.len());
        let mut kept = kept();
        // Another search can have read the same file in the meantime.
        if kept.size + size <= MAX_KEPT && kept.texts.insert(file, text.clone()).is_none() {
            kept.size += size;
        }
        text
    }
}

#[derive(Default)]
struct Progress {
    is_cancelled: AtomicBool,
    /// The next file for one of the threads
    next: AtomicUsize,
    done: AtomicUsize,
    places: AtomicUsize,
}

/// A search which is running or has ended. It stops when it is dropped.
pub struct Search {
    receiver: Receiver<Found>,
    progress: Arc<Progress>,
    /// How many files are read
    pub total: usize,
    pub is_running: bool,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.progress.is_cancelled.store(true, Ordering::Relaxed);
    }
}

impl Search {
    /// Starts to search. `notify` is called when there are results. Zero threads means one less than the computer has, so that
    /// the window still reacts.
    pub fn start<L: Library>(
        library: &Arc<L>,
        texts: &Arc<Texts>,
        pattern: Pattern,
        threads: usize,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let mut files: Vec<(u8, usize)> = (0..library.count()).filter_map(|file| Some((order(library.kind(file))?, file))).collect();
        files.sort_unstable();
        let (sender, receiver) = channel();
        let progress = Arc::new(Progress::default());
        let total = files.len();
        let (library, texts, shared) = (library.clone(), texts.clone(), progress.clone());
        std::thread::spawn(move || {
            find_names(&*library, &pattern, &sender);
            notify();
            let available = std::thread::available_parallelism().map_or(2, usize::from);
            let threads = if threads == 0 { available.saturating_sub(1).max(1) } else { threads };
            std::thread::scope(|scope| {
                for _ in 0..threads.min(files.len()) {
                    let (sender, pattern) = (sender.clone(), pattern.clone());
                    let (library, texts, files, shared, notify) = (&*library, &*texts, &files, &*shared, &notify);
                    scope.spawn(move || find_places(library, texts, &pattern, files, shared, &sender, notify));
                }
            });
            // The end of the search is only known when nobody can send anything.
            drop(sender);
            notify();
        });
        Self { receiver, progress, total, is_running: true }
    }

    /// The next file with results, if one has arrived
    pub fn next(&mut self) -> Option<Found> {
        match self.receiver.try_recv() {
            Ok(found) => Some(found),
            Err(error) => {
                self.is_running &= error != TryRecvError::Disconnected;
                None
            }
        }
    }

    pub fn done(&self) -> usize {
        self.progress.done.load(Ordering::Relaxed)
    }

    /// Whether there are more places than those which are shown
    pub fn is_full(&self) -> bool {
        self.progress.places.load(Ordering::Relaxed) > MAX_PLACES
    }
}

fn find_names(library: &impl Library, pattern: &Pattern, sender: &Sender<Found>) {
    for file in 0..library.count() {
        let name: Vec<Range<usize>> = pattern.ranges(file_name(library.path(file))).collect();
        if !name.is_empty() && sender.send(Found { file, name, places: Vec::new() }).is_err() {
            return;
        }
    }
}

/// The work of one thread
fn find_places(
    library: &impl Library,
    texts: &Texts,
    pattern: &Pattern,
    files: &[(u8, usize)],
    progress: &Progress,
    sender: &Sender<Found>,
    notify: &(impl Fn() + Sync),
) {
    while let Some(&(_, file)) = files.get(progress.next.fetch_add(1, Ordering::Relaxed)) {
        if progress.is_cancelled.load(Ordering::Relaxed) || progress.places.load(Ordering::Relaxed) > MAX_PLACES {
            return;
        }
        if let Some(text) = texts.get(library, file) {
            // One more shows that there are others.
            let mut places = pattern.places(&text, MAX_PLACES + 1);
            let before = progress.places.fetch_add(places.len(), Ordering::Relaxed);
            places.truncate(MAX_PLACES.saturating_sub(before));
            if !places.is_empty() && sender.send(Found { file, name: Vec::new(), places }).is_err() {
                return;
            }
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
        notify();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Files with a path, a kind and a content
    pub struct Shelf(pub Vec<(&'static str, FileKind, &'static str)>);

    impl Library for Shelf {
        fn count(&self) -> usize {
            self.0.len()
        }

        fn path(&self, file: usize) -> &str {
            self.0[file].0
        }

        fn kind(&self, file: usize) -> FileKind {
            self.0[file].1
        }

        fn text(&self, file: usize) -> Option<String> {
            assert_ne!(self.0[file].2, "broken");
            Some(self.0[file].2.to_owned())
        }
    }

    fn query(text: &str, options: &str) -> Query {
        let has = |option| options.contains(option);
        Query { text: text.to_owned(), is_case_sensitive: has('c'), is_whole_word: has('w'), is_regex: has('r') }
    }

    /// The lines and the found parts
    fn find(text: &str, options: &str, content: &str) -> Vec<(usize, String)> {
        let lines: Vec<&str> = content.lines().collect();
        let places = Pattern::new(&query(text, options)).expect("a pattern").places(content, 100);
        places.into_iter().map(|place| (place.line, lines[place.line][place.range].to_owned())).collect()
    }

    fn found(line: usize, text: &str) -> (usize, String) {
        (line, text.to_owned())
    }

    #[test]
    fn options_change_what_is_found() {
        let content = "Player player;\r\nPlayerData data;\n\nthe_player.Move(1.5f);";
        assert_eq!(find("player", "", content), [found(0, "Player"), found(0, "player"), found(1, "Player"), found(3, "player")]);
        assert_eq!(find("player", "c", content), [found(0, "player"), found(3, "player")]);
        assert_eq!(find("player", "w", content), [found(0, "Player"), found(0, "player")]);
        assert_eq!(find("Player", "cw", content), [found(0, "Player")]);
        // Without the option, these characters have no meaning.
        assert_eq!(find("1.5f)", "w", content), [found(3, "1.5f)")]);
        assert_eq!(find("p.a", "", content), []);
        assert_eq!(find("p.a|DATA", "r", content).len(), 6);
        assert_eq!(find(r"^\w+ data;$", "r", content), [found(1, "PlayerData data;")]);
        assert_eq!(find(r"\s+", "r", content), [found(0, " "), found(1, " ")]);
        assert_eq!(find(r"^p|;$", "r", content), [found(0, "P"), found(0, ";"), found(1, "P"), found(1, ";"), found(3, ";")]);
        // A place in the whole text can start in a line before the one with the place.
        assert_eq!(find(r"\s+x|b", "r", "a \r\n\r\n  x\nb\n"), [found(2, "  x"), found(3, "b")]);
        assert_eq!(find("x*", "r", content), []);
        assert_eq!(find("TIẾNG", "", "Tiếng Việt"), [found(0, "Tiếng")]);
    }

    #[test]
    fn mistakes_in_expressions_are_explained() {
        assert_eq!(Pattern::new(&query("(a", "rw")).err().as_deref(), Some("unclosed group"));
        assert!(Pattern::new(&query("(a", "")).is_ok());
    }

    #[test]
    fn previews_are_short_and_mark_the_place() {
        let shown = |text: &str, range: Range<usize>| {
            let place = place(0, text, range);
            (place.preview[place.marked.clone()].to_owned(), place.preview)
        };
        assert_eq!(shown("\t\tint count;", 6..11), ("count".to_owned(), "int count;".to_owned()));
        assert_eq!(shown("  a", 0..2), ("  ".to_owned(), "  a".to_owned()));
        assert_eq!(shown("  a = b", 0..3), ("a".to_owned(), "a = b".to_owned()));
        let long = format!("{}é{}", "ế".repeat(100), "ö".repeat(1000));
        let (marked, preview) = shown(&long, 300..302);
        assert_eq!(marked, "é");
        assert_eq!(preview.chars().count(), 1 + BEFORE + 1 + AFTER + 1);
        let (marked, _) = shown(&long, 0..long.len());
        assert_eq!(marked.chars().count(), AFTER);
    }

    #[test]
    fn names_and_contents_are_searched() {
        let shelf = Arc::new(Shelf(vec![
            ("Assets/Enemy.cs", FileKind::Script, "class Enemy {}\nEnemy enemy;"),
            ("Assets/enemy.png", FileKind::Texture, "broken"),
            ("Assets/Enemies/Other.cs", FileKind::Script, "broken"),
            ("Assets/a.txt", FileKind::Text, "no"),
        ]));
        let texts = Arc::new(Texts::default());
        for _ in 0..2 {
            let pattern = Pattern::new(&query("enemy", "")).expect("a pattern");
            let mut search = Search::start(&shelf, &texts, pattern, 3, || {});
            let mut all: Vec<(usize, usize, usize)> = Vec::new();
            while search.is_running {
                all.extend(search.next().map(|found| (found.file, found.name.len(), found.places.len())));
            }
            all.sort_unstable();
            // The name of the folder does not count.
            assert_eq!(all, [(0, 0, 3), (0, 1, 0), (1, 1, 0)]);
            assert_eq!((search.done(), search.total, search.is_full()), (3, 3, false));
        }
    }

    #[test]
    fn too_many_places_end_the_search() {
        let content: &'static str = "a ".repeat(MAX_PLACES / 2 + 1).leak();
        let shelf = Arc::new(Shelf(vec![("a", FileKind::Text, content), ("b", FileKind::Text, content), ("c", FileKind::Text, content)]));
        let pattern = Pattern::new(&query("a", "")).expect("a pattern");
        let mut search = Search::start(&shelf, &Arc::default(), pattern, 1, || {});
        let mut count = 0;
        while search.is_running {
            count += search.next().map_or(0, |found| found.places.len());
        }
        assert_eq!((count, search.is_full()), (MAX_PLACES, true));
    }
}
