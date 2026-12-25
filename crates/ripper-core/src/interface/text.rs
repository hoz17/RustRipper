//! Arranges and draws the texts of an interface, with the fonts of the game.
//!
//! Fonts of TextMesh Pro are images, in which each pixel has the distance to the edge of the letter. Other fonts are files
//! with outlines.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use glam::{Affine2, Mat2, Vec2, Vec4, vec2, vec4};
use ripper_io::{Bytes, Value};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::paint::{Canvas, Clip, Rect, sample};
use super::{color, vector};
use crate::class;
use crate::game::AssetId;
use crate::project::Project;
use crate::texture::Image;

/// How a text looks and where it is in its rectangle
#[derive(Clone, Debug)]
pub struct Style {
    pub font: Option<AssetId>,
    pub size: f32,
    /// The smallest and the largest size, if the size depends on the space
    pub sizes: Option<(f32, f32)>,
    pub wraps: bool,
    /// From 0 (left and bottom) to 1 (right and top)
    pub alignment: Vec2,
    pub color: Vec4,
    /// The colors of the corners of each letter: upper left, upper right, lower left, lower right
    pub gradient: Option<[Vec4; 4]>,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_uppercase: bool,
    /// Additional space after each letter, for text of the size 1
    pub letter_spacing: f32,
    /// Additional space between lines, for text of the size 1
    pub line_spacing: f32,
    /// How far lines are apart, compared to what the font wants
    pub line_factor: f32,
    /// Whether the text has tags for colors and sizes
    pub is_rich: bool,
    /// Whether lines are left out if there is no space for them
    pub drops_lines: bool,
    /// The space at the left, upper, right and lower side
    pub margin: Vec4,
    pub sprites: Option<AssetId>,
    pub material: Option<AssetId>,
}

/// The settings of a material for fonts with distances
#[derive(Clone, Copy, Debug)]
struct Look {
    face: Vec4,
    dilate: f32,
    softness: f32,
    outline: Option<(f32, Vec4)>,
    underlay: Option<Underlay>,
    bold: f32,
    normal: f32,
}

#[derive(Clone, Copy, Debug)]
struct Underlay {
    color: Vec4,
    offset: Vec2,
    dilate: f32,
    softness: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { face: Vec4::ONE, dilate: 0.0, softness: 0.0, outline: None, underlay: None, bold: 0.75, normal: 0.0 }
    }
}

struct Font {
    face: Face,
    /// The highest and the lowest place of letters and the distance of lines, for text of the size 1
    ascent: f32,
    descent: f32,
    line: f32,
    spacing: f32,
    /// Fonts with the letters which this one does not have
    others: Vec<AssetId>,
}

enum Face {
    Atlas { pages: Vec<Arc<Image>>, letters: HashMap<u32, AtlasLetter>, spread: f32, has_distances: bool },
    Outlines(Bytes),
}

/// A letter or symbol in an image
#[derive(Clone, Copy, Debug)]
struct AtlasLetter {
    page: usize,
    /// The place in the image from its lower left corner
    place: Rect,
    /// How large a pixel is for text of the size 1
    scale: f32,
    /// The upper left corner of the image from the place of the letter, and how far the next letter is, for text of the size 1
    bearing: Vec2,
    advance: f32,
}

/// Symbols which can be used in texts
struct Symbols {
    sheet: Arc<Image>,
    names: HashMap<String, usize>,
    letters: Vec<AtlasLetter>,
    /// Symbols without a size of their own are as high as letters.
    has_size: bool,
}

/// Fonts are read once for all texts.
pub struct Fonts<'a> {
    project: &'a Project,
    known: Mutex<HashMap<AssetId, Option<Arc<Font>>>>,
    symbols: Mutex<HashMap<AssetId, Option<Arc<Symbols>>>>,
    /// Used for letters which no other font has
    last: Vec<AssetId>,
    default_symbols: Option<AssetId>,
}

/// A part of a text which is drawn at once
#[derive(Clone)]
struct Letter {
    what: What,
    size: f32,
    color: Vec4,
    is_bold: bool,
    is_italic: bool,
    advance: f32,
    ascent: f32,
    descent: f32,
    gap: f32,
}

#[derive(Clone)]
enum What {
    Letter(Arc<Font>, u32),
    Symbol(Arc<Symbols>, usize),
    /// Lines can end here.
    Space,
    Nothing,
    End,
}

/// A text of which the letters have places
pub struct Arranged {
    letters: Vec<(Letter, Vec2)>,
    look: Look,
    gradient: Option<[Vec4; 4]>,
}

/// A letter or a tag of a text
struct Part {
    letter: char,
    symbol: Option<String>,
    size: f32,
    color: Vec4,
    is_bold: bool,
    is_italic: bool,
}

impl<'a> Fonts<'a> {
    pub fn new(project: &'a Project, last: Vec<AssetId>, default_symbols: Option<AssetId>) -> Self {
        Self { project, known: Mutex::default(), symbols: Mutex::default(), last, default_symbols }
    }

    fn font(&self, id: AssetId) -> Option<Arc<Font>> {
        if let Some(known) = self.known.lock().unwrap().get(&id) {
            return known.clone();
        }
        let font = Font::read(self.project, id).map(Arc::new);
        self.known.lock().unwrap().insert(id, font.clone());
        font
    }

    fn symbols(&self, id: AssetId) -> Option<Arc<Symbols>> {
        if let Some(known) = self.symbols.lock().unwrap().get(&id) {
            return known.clone();
        }
        let symbols = Symbols::read(self.project, id).map(Arc::new);
        self.symbols.lock().unwrap().insert(id, symbols.clone());
        symbols
    }

    /// The font with a letter: the wanted one, or one of the others which it names.
    fn find(&self, wanted: Option<AssetId>, letter: char) -> Option<(Arc<Font>, f32)> {
        let mut waiting: Vec<AssetId> = self.last.iter().rev().copied().collect();
        waiting.extend(wanted);
        let mut seen = Vec::new();
        while let Some(id) = waiting.pop() {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let Some(font) = self.font(id) else { continue };
            if let Some(advance) = font.advance(letter) {
                return Some((font, advance));
            }
            waiting.extend(font.others.iter().rev());
        }
        let font = system_font()?;
        let advance = font.advance(letter)?;
        Some((font, advance))
    }

    /// Finds the letters of a text.
    fn letters(&self, text: &str, style: &Style, size: f32) -> Vec<Letter> {
        let main = style.font.and_then(|id| self.font(id));
        let (ascent, descent, line, spacing) = main.as_ref().map_or((0.9, -0.2, 1.1, 0.0), |f| (f.ascent, f.descent, f.line, f.spacing));
        let mut letters = Vec::new();
        for part in parse(text, style) {
            let size = size * part.size;
            let mut letter = Letter {
                what: What::Nothing,
                size,
                color: part.color,
                is_bold: part.is_bold,
                is_italic: part.is_italic,
                advance: 0.0,
                ascent: ascent * size,
                descent: descent * size,
                gap: (line - ascent + descent + (style.line_factor - 1.0) * line + style.line_spacing) * size,
            };
            if let Some(symbol) = &part.symbol {
                let symbols = style.sprites.or(self.default_symbols).and_then(|id| self.symbols(id));
                if let Some((symbols, index)) = symbols.and_then(|s| s.find(symbol).map(|index| (s, index))) {
                    let found = symbols.letters[index];
                    if !symbols.has_size {
                        // The symbol is as high as the letters of the font.
                        letter.size = size * ascent / (found.place.size().y * found.scale).max(1e-6);
                    }
                    letter.advance = found.advance * letter.size;
                    letter.what = What::Symbol(symbols, index);
                }
            } else if part.letter == '\n' {
                letter.what = What::End;
            } else if !is_invisible(part.letter) {
                if let Some((font, advance)) = self.find(style.font, part.letter) {
                    letter.advance = (advance + spacing + style.letter_spacing) * size;
                    letter.what = What::Letter(font, part.letter as u32);
                }
                if part.letter.is_whitespace() && part.letter != '\u{a0}' {
                    letter.advance = if letter.advance > 0.0 { letter.advance } else { 0.25 * size };
                    letter.what = What::Space;
                }
            }
            letters.push(letter);
        }
        letters
    }

    /// The width and the height of a text, if it can be as wide as this
    pub fn measure(&self, text: &str, style: &Style, width: f32) -> Vec2 {
        let size = style.sizes.map_or(style.size, |(_, largest)| largest);
        let margin = vec2(style.margin.x + style.margin.z, style.margin.y + style.margin.w);
        let letters = self.letters(text, style, size);
        lines(&letters, style.wraps.then_some(width - margin.x)).size() + margin
    }

    /// Puts a text into a rectangle.
    pub fn arrange(&self, text: &str, style: &Style, rect: Rect) -> Arranged {
        let rect = Rect { min: rect.min + vec2(style.margin.x, style.margin.w), max: rect.max - vec2(style.margin.z, style.margin.y) };
        let space = rect.size();
        let width = style.wraps.then_some(space.x);
        let mut size = style.size;
        if let Some((smallest, largest)) = style.sizes {
            // The largest size with which the text fits
            let fits = |size: f32| {
                let needed = lines(&self.letters(text, style, size), width).size();
                needed.x <= space.x + 0.01 && needed.y <= space.y + 0.01
            };
            let (mut low, mut high) = (smallest.min(largest), largest);
            if fits(high) {
                low = high;
            }
            for _ in 0..8 {
                let middle = (low + high) / 2.0;
                if high - low < 0.25 {
                    break;
                }
                if fits(middle) { low = middle } else { high = middle }
            }
            size = low;
        }
        let letters = self.letters(text, style, size);
        let mut lines = lines(&letters, width);
        if style.drops_lines {
            while lines.0.len() > 1 && lines.size().y > space.y + 0.5 {
                lines.0.pop();
            }
        }
        let mut top = rect.min.y + space.y * style.alignment.y + lines.size().y * (1.0 - style.alignment.y);
        let mut result = Vec::new();
        for (index, line) in lines.0.iter().enumerate() {
            if index > 0 {
                top -= line.gap;
            }
            let baseline = top - line.ascent;
            let mut x = rect.min.x + (space.x - line.width) * style.alignment.x;
            for letter in &letters[line.start..line.end] {
                result.push((letter.clone(), vec2(x, baseline)));
                x += letter.advance;
            }
            top = baseline + line.descent;
        }
        let font = style.font.filter(|&id| self.project.game.class_id(id) == class::MONO_BEHAVIOUR);
        let material = style.material.filter(|_| font.is_some());
        let look = material.and_then(|id| Look::read(self.project, id)).unwrap_or_default();
        Arranged { letters: result, look, gradient: style.gradient }
    }
}

/// A line of a text: its letters and how much space they need
struct Line {
    start: usize,
    end: usize,
    width: f32,
    ascent: f32,
    descent: f32,
    gap: f32,
}

struct Lines(Vec<Line>);

impl Lines {
    fn size(&self) -> Vec2 {
        let height = self.0.iter().map(|l| l.ascent - l.descent).sum::<f32>() + self.0.iter().skip(1).map(|l| l.gap).sum::<f32>();
        vec2(self.0.iter().map(|l| l.width).fold(0.0, f32::max), height)
    }
}

/// Divides letters into lines. Words which are too long for a line are divided too.
fn lines(letters: &[Letter], width: Option<f32>) -> Lines {
    let mut result = Vec::new();
    let mut start = 0;
    while start < letters.len() || start == 0 {
        let mut x = 0.0;
        // Where the line can end, and where the next one starts
        let mut last: Option<(usize, usize)> = None;
        let mut end = letters.len();
        let mut next = letters.len();
        for (index, letter) in letters.iter().enumerate().skip(start) {
            match letter.what {
                What::End => {
                    (end, next) = (index, index + 1);
                    break;
                }
                What::Space => last = Some((index, index + 1)),
                _ if width.is_some_and(|width| x + letter.advance > width + 0.01) && index > start => {
                    (end, next) = last.unwrap_or((index, index));
                    break;
                }
                _ => {}
            }
            x += letter.advance;
        }
        let used = &letters[start..end];
        // A line without letters is as high as the end of the line.
        let measured = if used.is_empty() { &letters[start.min(letters.len())..next.min(letters.len())] } else { used };
        let visible = used.iter().rposition(|l| !matches!(l.what, What::Space)).map_or(0, |i| i + 1);
        result.push(Line {
            start,
            end,
            width: used[..visible].iter().map(|l| l.advance).sum(),
            ascent: measured.iter().map(|l| l.ascent).fold(0.0, f32::max),
            descent: measured.iter().map(|l| l.descent).fold(0.0, f32::min),
            gap: measured.iter().map(|l| l.gap).fold(f32::NEG_INFINITY, f32::max).max(-1e6),
        });
        start = next;
        if start >= letters.len() {
            break;
        }
    }
    Lines(result)
}

/// Letters which only tell how others are arranged
fn is_invisible(letter: char) -> bool {
    matches!(letter, '\r' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' | '\u{fe00}'..='\u{fe0f}' | '\u{ad}')
}

/// Applies the tags of a text.
fn parse(text: &str, style: &Style) -> Vec<Part> {
    let mut result = Vec::new();
    let mut sizes = vec![1.0];
    let mut colors = vec![style.color];
    let (mut bold, mut italic, mut upper) = (i32::from(style.is_bold), i32::from(style.is_italic), i32::from(style.is_uppercase));
    let mut rest = text;
    while let Some(letter) = rest.chars().next() {
        let (size, color) = (sizes.last().copied().unwrap_or(1.0), colors.last().copied().unwrap_or(style.color));
        let (is_bold, is_italic) = (bold > 0, italic > 0);
        let part = |letter: char, symbol: Option<String>| Part { letter, symbol, size, color, is_bold, is_italic };
        if letter == '<' && style.is_rich {
            // Tags are short, and other text can contain the letter.
            let tag = rest[1..].find('>').filter(|&end| end < 128).map(|end| &rest[1..=end]);
            if let Some(tag) = tag {
                let (name, value) = tag.split_once(['=', ' ']).unwrap_or((tag, ""));
                let value = value.trim().trim_matches('"');
                let mut is_known = true;
                match name.to_ascii_lowercase().as_str() {
                    "b" => bold += 1,
                    "/b" => bold -= 1,
                    "i" => italic += 1,
                    "/i" => italic -= 1,
                    "uppercase" | "allcaps" => upper += 1,
                    "/uppercase" | "/allcaps" => upper -= 1,
                    "br" => result.push(part('\n', None)),
                    "size" => {
                        let last = size;
                        let base = style.size.max(0.01);
                        let number = |text: &str| text.trim_end_matches("px").parse::<f32>().ok();
                        let size = match value.strip_suffix('%') {
                            Some(percent) => number(percent).map(|p| p / 100.0),
                            None if value.starts_with(['+', '-']) => number(value).map(|n| last + n / base),
                            None => number(value.trim_end_matches("em")).map(|n| if value.ends_with("em") { n } else { n / base }),
                        };
                        sizes.push(size.unwrap_or(last).max(0.0));
                    }
                    "/size" if sizes.len() > 1 => drop(sizes.pop()),
                    "color" => colors.push(named_color(value).map_or(style.color, |c| c * vec4(1.0, 1.0, 1.0, style.color.w))),
                    "/color" if colors.len() > 1 => drop(colors.pop()),
                    "alpha" => {
                        let alpha = u8::from_str_radix(value.trim_start_matches('#'), 16).unwrap_or(255);
                        colors.push(color.truncate().extend(f32::from(alpha) / 255.0));
                    }
                    "sprite" => {
                        let last = value.rsplit('=').next().unwrap_or(value).trim_matches('"');
                        let last = if tag.contains("name=") {
                            tag.split("name=").nth(1).unwrap_or(last).trim_start_matches('"').split(['"', ' ']).next().unwrap_or(last)
                        } else if tag.contains("index=") {
                            tag.split("index=").nth(1).unwrap_or(last).split(' ').next().unwrap_or(last)
                        } else {
                            last
                        };
                        result.push(part('\u{fffc}', Some(last.to_owned())));
                    }
                    color if color.starts_with('#') && tag.len() <= 9 => match named_color(tag) {
                        Some(color) => colors.push(color * vec4(1.0, 1.0, 1.0, style.color.w)),
                        None => is_known = false,
                    },
                    other => {
                        const OTHERS: [&str; 22] = [
                            "align",
                            "cspace",
                            "font",
                            "font-weight",
                            "gradient",
                            "indent",
                            "line-height",
                            "line-indent",
                            "link",
                            "lowercase",
                            "margin",
                            "mark",
                            "material",
                            "mspace",
                            "nobr",
                            "noparse",
                            "pos",
                            "quad",
                            "rotate",
                            "s",
                            "smallcaps",
                            "space",
                        ];
                        const MORE: [&str; 7] = ["style", "sub", "sup", "u", "voffset", "width", "size"];
                        let name = other.trim_start_matches('/');
                        is_known = OTHERS.contains(&name) || MORE.contains(&name) || name == "color";
                    }
                }
                if is_known {
                    rest = &rest[tag.len() + 2..];
                    continue;
                }
            }
        }
        rest = &rest[letter.len_utf8()..];
        // Texts in the editor can have the letters `\n` for the end of a line.
        if letter == '\\' && rest.starts_with('n') {
            rest = &rest[1..];
            result.push(part('\n', None));
        } else if upper > 0 {
            result.extend(letter.to_uppercase().map(|letter| part(letter, None)));
        } else {
            result.push(part(letter, None));
        }
    }
    result
}

/// Reads a color such as `#FF8000`, `#F80` or `red`.
fn named_color(text: &str) -> Option<Vec4> {
    let text = text.trim().trim_matches('"');
    if let Some(digits) = text.strip_prefix('#') {
        let digit = |index: usize| digits.as_bytes().get(index).and_then(|&b| char::from(b).to_digit(16)).map(|d| d as f32);
        let color = |i: usize| match digits.len() {
            3 | 4 => digit(i).map(|d| d / 15.0),
            6 | 8 => Some((digit(i * 2)? * 16.0 + digit(i * 2 + 1)?) / 255.0),
            _ => None,
        };
        return Some(vec4(color(0)?, color(1)?, color(2)?, if matches!(digits.len(), 4 | 8) { color(3)? } else { 1.0 }));
    }
    let number = match text.to_ascii_lowercase().as_str() {
        "red" => 0xFF0000,
        "green" => 0x008000,
        "lime" => 0x00FF00,
        "blue" => 0x0000FF,
        "white" => 0xFFFFFF,
        "black" => 0x000000,
        "yellow" => 0xFFFF00,
        "orange" => 0xFFA500,
        "purple" => 0x800080,
        "cyan" | "aqua" => 0x00FFFF,
        "magenta" | "fuchsia" => 0xFF00FF,
        "grey" | "gray" => 0x808080,
        "silver" => 0xC0C0C0,
        "brown" => 0xA52A2A,
        "lightblue" => 0xADD8E6,
        "darkblue" => 0x0000A0,
        "navy" => 0x000080,
        "teal" => 0x008080,
        "olive" => 0x808000,
        "maroon" => 0x800000,
        _ => return None,
    };
    let part = |shift: u32| (number >> shift & 255) as f32 / 255.0;
    Some(vec4(part(16), part(8), part(0), 1.0))
}

/// The font of the system for letters which are not in the game. Unity does the same for its built-in font.
fn system_font() -> Option<Arc<Font>> {
    static FONT: OnceLock<Option<Arc<Font>>> = OnceLock::new();
    FONT.get_or_init(|| {
        let folder = std::env::var_os("WINDIR").map(|folder| std::path::Path::new(&folder).join("Fonts"));
        let places = folder.map(|f| f.join("arial.ttf")).into_iter().chain(
            ["/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"]
                .map(Into::into),
        );
        let data = places.into_iter().find_map(|path| std::fs::read(path).ok())?;
        Font::with_outlines(Bytes::from(data)).map(Arc::new)
    })
    .clone()
}

impl Font {
    fn read(project: &Project, id: AssetId) -> Option<Font> {
        let value = project.game.read(id).ok()?;
        if project.game.class_id(id) != class::MONO_BEHAVIOUR {
            return Font::with_outlines(value.at("m_FontData").as_bytes()?.clone());
        }
        let resolve = |pointer| project.game.resolve(id.file, pointer);
        let info = value.get("m_FaceInfo").or_else(|| value.get("m_fontInfo"))?;
        // Older versions of TextMesh Pro have other names for the same things.
        let number = |names: [&str; 2]| names.iter().find_map(|name| info.get(name)).and_then(Value::as_f32);
        let size = number(["m_PointSize", "PointSize"]).filter(|&size| size > 0.0)?;
        let scale = number(["m_Scale", "Scale"]).filter(|&scale| scale > 0.0).unwrap_or(1.0) / size;
        let pages: Vec<Option<Arc<Image>>> = match value.get("m_AtlasTextures") {
            Some(pages) => pages.items().iter().map(|p| project.texture(resolve(p.as_pointer()?)?).ok()).collect(),
            None => vec![resolve(value.pointer("atlas")).and_then(|id| project.texture(id).ok())],
        };
        let pages: Vec<Arc<Image>> = pages.into_iter().map(|page| page.unwrap_or_else(|| Arc::new(Image::new(1, 1)))).collect();
        let mut letters = HashMap::new();
        let glyphs = atlas_letters(value.at("m_GlyphTable"), scale);
        for letter in value.at("m_CharacterTable").items() {
            if let Some(&found) = glyphs.get(&letter.int("m_GlyphIndex")).filter(|g| g.page < pages.len()) {
                letters.insert(letter.int("m_Unicode") as u32, found.scaled(letter.float("m_Scale")));
            }
        }
        for old in value.at("m_glyphInfoList").items() {
            let [x, y, width, height, left, top, advance] =
                ["x", "y", "width", "height", "xOffset", "yOffset", "xAdvance"].map(|name| old.float(name));
            // The place in the image is counted from above here.
            let y = pages[0].height as f32 - y - height;
            let place = Rect { min: vec2(x, y), max: vec2(x + width, y + height) };
            let letter = AtlasLetter { page: 0, place, scale, bearing: vec2(left, top) * scale, advance: advance * scale };
            letters.insert(old.int("id") as u32, letter);
        }
        let padding = value.get("m_AtlasPadding").and_then(Value::as_f32).or(number(["Padding", "Padding"])).unwrap_or(5.0);
        let mode = value.int("m_AtlasRenderMode");
        let mut others: Vec<AssetId> = resolve(value.pointer("m_SourceFontFile")).into_iter().collect();
        for name in ["m_FallbackFontAssetTable", "fallbackFontAssets"] {
            others.extend(value.at(name).items().iter().filter_map(|p| resolve(p.as_pointer()?)));
        }
        Some(Font {
            face: Face::Atlas { pages, letters, spread: padding + 1.0, has_distances: mode == 0 || mode & 0x60 != 0 },
            ascent: number(["m_AscentLine", "Ascender"]).unwrap_or(0.0) * scale,
            descent: number(["m_DescentLine", "Descender"]).unwrap_or(0.0) * scale,
            line: number(["m_LineHeight", "LineHeight"]).unwrap_or(0.0) * scale,
            spacing: value.float("normalSpacingOffset") * 0.01,
            others,
        })
    }

    fn with_outlines(data: Bytes) -> Option<Font> {
        let font = FontRef::from_index(&data, 0).ok()?;
        let metrics = font.metrics(Size::new(1.0), LocationRef::default());
        let (ascent, descent) = (metrics.ascent, metrics.descent);
        let line = ascent - descent + metrics.leading;
        Some(Font { face: Face::Outlines(data), ascent, descent, line, spacing: 0.0, others: Vec::new() })
    }

    /// How far the next letter is for text of the size 1, if the font has the letter
    fn advance(&self, letter: char) -> Option<f32> {
        match &self.face {
            Face::Atlas { letters, .. } => letters.get(&(letter as u32)).map(|l| l.advance),
            Face::Outlines(data) => {
                let font = FontRef::from_index(data, 0).ok()?;
                let glyph = font.charmap().map(letter)?;
                font.glyph_metrics(Size::new(1.0), LocationRef::default()).advance_width(glyph)
            }
        }
    }
}

impl AtlasLetter {
    fn scaled(self, factor: f32) -> Self {
        let factor = if factor > 0.0 { factor } else { 1.0 };
        Self { scale: self.scale * factor, bearing: self.bearing * factor, advance: self.advance * factor, ..self }
    }
}

/// Reads the table with the places of letters or symbols in an image.
fn atlas_letters(table: &Value, scale: f32) -> HashMap<i64, AtlasLetter> {
    let read = |value: &Value| {
        let [x, y, width, height] = ["m_X", "m_Y", "m_Width", "m_Height"].map(|name| value.at("m_GlyphRect").float(name));
        let metrics = value.at("m_Metrics");
        let letter = AtlasLetter {
            page: value.int("m_AtlasIndex") as usize,
            place: Rect { min: vec2(x, y), max: vec2(x + width, y + height) },
            scale,
            bearing: vec2(metrics.float("m_HorizontalBearingX"), metrics.float("m_HorizontalBearingY")) * scale,
            advance: metrics.float("m_HorizontalAdvance") * scale,
        };
        (value.int("m_Index"), letter.scaled(value.float("m_Scale")))
    };
    table.items().iter().map(read).collect()
}

impl Symbols {
    fn read(project: &Project, id: AssetId) -> Option<Symbols> {
        let value = project.game.read(id).ok()?;
        let sheet = project.texture(project.game.resolve(id.file, value.pointer("spriteSheet"))?).ok()?;
        let size = value.float("m_FaceInfo.m_PointSize");
        let has_size = size > 0.0;
        let scale = if has_size { value.float("m_FaceInfo.m_Scale").max(1e-3) / size } else { 1.0 };
        let table = value.get("m_GlyphTable").filter(|t| !t.items().is_empty()).unwrap_or(value.at("m_SpriteGlyphTable"));
        let glyphs = atlas_letters(table, scale);
        let (mut names, mut letters) = (HashMap::new(), Vec::new());
        for symbol in value.at("m_SpriteCharacterTable").items() {
            let found = glyphs.get(&symbol.int("m_GlyphIndex"))?;
            names.entry(symbol.str("m_Name").to_owned()).or_insert(letters.len());
            letters.push(found.scaled(symbol.float("m_Scale")));
        }
        Some(Symbols { sheet, names, letters, has_size })
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.names.get(name).copied().or_else(|| name.parse().ok()).filter(|&index| index < self.letters.len())
    }
}

impl Look {
    fn read(project: &Project, id: AssetId) -> Option<Look> {
        let value = project.game.read(id).ok()?;
        let find = |list: &str, wanted: &str| {
            let entries = value.at("m_SavedProperties").at(list).entries();
            let is_wanted = |key: &Value| key.as_str().unwrap_or_else(|| key.str("name")) == wanted;
            entries.iter().find(|(key, _)| is_wanted(key)).map(|(_, value)| value.clone())
        };
        let number = |name: &str, default: f32| find("m_Floats", name).and_then(|v| v.as_f32()).unwrap_or(default);
        let read_color = |name: &str, default: Vec4| find("m_Colors", name).map_or(default, |v| color(&v));
        let words = |name: &str| value.at(name).items().iter().any(|word| word.as_str() == Some("UNDERLAY_ON"));
        let has_underlay = value.str("m_ShaderKeywords").contains("UNDERLAY_ON") || words("m_ValidKeywords");
        let (ratio, underlay_ratio) = (number("_ScaleRatioA", 1.0), number("_ScaleRatioC", 1.0));
        let outline = number("_OutlineWidth", 0.0) * ratio;
        Some(Look {
            face: read_color("_FaceColor", Vec4::ONE),
            dilate: number("_FaceDilate", 0.0) * ratio,
            softness: number("_OutlineSoftness", 0.0) * ratio,
            outline: (outline > 0.0).then(|| (outline, read_color("_OutlineColor", vec4(0.0, 0.0, 0.0, 1.0)))),
            underlay: has_underlay.then(|| Underlay {
                color: read_color("_UnderlayColor", vec4(0.0, 0.0, 0.0, 0.5)),
                offset: vec2(number("_UnderlayOffsetX", 0.0), number("_UnderlayOffsetY", 0.0)) * underlay_ratio,
                dilate: number("_UnderlayDilate", 0.0) * underlay_ratio,
                softness: number("_UnderlaySoftness", 0.0) * underlay_ratio,
            }),
            bold: number("_WeightBold", 0.75) * ratio,
            normal: number("_WeightNormal", 0.0) * ratio,
        })
    }
}

/// Multiplies a color with its alpha.
fn premultiplied(color: Vec4) -> Vec4 {
    (color.truncate() * color.w).extend(color.w)
}

impl Arranged {
    /// Draws the text. The matrix turns the places into pixels. Shadows replace the color and move the text.
    pub fn draw(&self, canvas: &mut Canvas, clip: &Clip, matrix: Affine2, tint: Vec4, shadow: Option<Vec4>) {
        for (letter, place) in &self.letters {
            let matrix = matrix * Affine2::from_translation(*place);
            let own = shadow.map_or(letter.color * tint, |color| color.truncate().extend(color.w * letter.color.w * tint.w));
            match &letter.what {
                What::Letter(font, code) => match &font.face {
                    Face::Atlas { pages, letters, spread, has_distances } => {
                        let Some(found) = letters.get(code) else { continue };
                        let spread = has_distances.then_some(*spread);
                        self.draw_atlas(canvas, clip, matrix, letter, &pages[found.page], *found, spread, own);
                    }
                    Face::Outlines(data) => self.draw_outlines(canvas, clip, matrix, letter, data, *code, own),
                },
                What::Symbol(symbols, index) => {
                    let color = vec4(1.0, 1.0, 1.0, own.w);
                    self.draw_atlas(canvas, clip, matrix, letter, &symbols.sheet, symbols.letters[*index], None, color);
                }
                What::Space | What::Nothing | What::End => {}
            }
        }
    }

    /// The color of a point in a letter, of which the place is given from 0 to 1
    fn shade(&self, place: Vec2) -> Vec4 {
        self.gradient.map_or(Vec4::ONE, |[upper_left, upper_right, lower_left, lower_right]| {
            lower_left.lerp(lower_right, place.x).lerp(upper_left.lerp(upper_right, place.x), place.y)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_atlas(
        &self,
        canvas: &mut Canvas,
        clip: &Clip,
        matrix: Affine2,
        letter: &Letter,
        page: &Image,
        found: AtlasLetter,
        spread: Option<f32>,
        color: Vec4,
    ) {
        let extent = found.place.size();
        if extent.x <= 0.0 || extent.y <= 0.0 {
            return;
        }
        // How large a pixel of the image is
        let unit = found.scale * letter.size;
        let corner = found.bearing * letter.size - vec2(0.0, extent.y * unit);
        let slant = if letter.is_italic { 0.25 } else { 0.0 };
        let matrix = matrix * Affine2::from_mat2(Mat2::from_cols(Vec2::X, vec2(slant, 1.0)));
        let pixels = matrix.matrix2.determinant().abs().sqrt() * unit;
        let footprint = Vec2::splat(1.0 / pixels.max(1e-6));
        let border = spread.map_or(0.0, |s| s - 1.0);
        let rect = Rect { min: corner - border * unit, max: corner + (extent + border) * unit };
        let at = |point: Vec2| found.place.min + (point - corner) / unit;
        let Some(spread) = spread else {
            canvas.rectangle(matrix, Rect { min: corner, max: corner + extent * unit }, clip, |point| {
                let pixel = sample(page, at(point), footprint);
                // Images of letters only have an alpha, symbols have colors.
                pixel * premultiplied(color * self.shade((point - corner) / (extent * unit))).truncate().extend(color.w)
            });
            return;
        };
        let look = &self.look;
        let sharpness = pixels * spread * 1.5;
        let weight = (if letter.is_bold { look.bold } else { look.normal }) / 4.0;
        let weight = (weight + look.dilate) * 0.5;
        if let Some(underlay) = look.underlay {
            let sharpness = sharpness / (1.0 + underlay.softness * sharpness);
            let bias = (0.5 - weight) * sharpness - 0.5 - underlay.dilate * 0.5 * sharpness;
            let moved = underlay.offset * spread * unit;
            let rect = Rect { min: rect.min + moved, max: rect.max + moved };
            let own = premultiplied(underlay.color * vec4(1.0, 1.0, 1.0, color.w));
            canvas.rectangle(matrix, rect, clip, |point| {
                own * (sample(page, at(point - moved), Vec2::ONE).w * sharpness - bias).clamp(0.0, 1.0)
            });
        }
        let sharpness = sharpness / (1.0 + look.softness * sharpness);
        let bias = (0.5 - weight) * sharpness - 0.5;
        canvas.rectangle(matrix, rect, clip, |point| {
            let distance = sample(page, at(point), Vec2::ONE).w * sharpness;
            let face = premultiplied(color * look.face * self.shade(((point - corner) / (extent * unit)).clamp(Vec2::ZERO, Vec2::ONE)));
            match look.outline {
                Some((width, outline)) => {
                    let width = width * 0.5 * sharpness;
                    let outline = premultiplied(outline * vec4(1.0, 1.0, 1.0, color.w));
                    let outline = face.lerp(outline, (width * 2.0).min(1.0).sqrt());
                    outline.lerp(face, (distance - bias - width).clamp(0.0, 1.0)) * (distance - bias + width).clamp(0.0, 1.0)
                }
                None => face * (distance - bias).clamp(0.0, 1.0),
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_outlines(&self, canvas: &mut Canvas, clip: &Clip, matrix: Affine2, letter: &Letter, data: &Bytes, code: u32, color: Vec4) {
        let Ok(font) = FontRef::from_index(data, 0) else { return };
        let Some(glyph) = char::from_u32(code).and_then(|c| font.charmap().map(c)) else { return };
        let slant = if letter.is_italic { 0.2 } else { 0.0 };
        let matrix = matrix * Affine2::from_mat2(Mat2::from_cols(Vec2::X, vec2(slant, 1.0)) * letter.size);
        let lines = outlines(&font, glyph, matrix);
        let back = matrix.inverse();
        // The width of a border for text of the size 1
        let spread = 0.075;
        let around = |canvas: &mut Canvas, width: f32, moved: Vec2, color: Vec4| {
            for step in 0..if width > 0.0 { 12 } else { 1 } {
                let direction = Vec2::from_angle(step as f32 * std::f32::consts::TAU / 12.0) * width + moved;
                let moved = matrix.transform_vector2(direction);
                let lines: Vec<_> = lines.iter().map(|&(a, b)| (a + moved, b + moved)).collect();
                canvas.shape(&lines, clip, |_| color);
            }
        };
        let is_visible = color.w > 0.99;
        if let Some(underlay) = self.look.underlay.filter(|_| is_visible) {
            around(canvas, underlay.dilate.max(0.0) * spread, underlay.offset * spread, premultiplied(underlay.color));
        }
        if let Some((width, outline)) = self.look.outline.filter(|_| is_visible) {
            around(canvas, width * spread, Vec2::ZERO, premultiplied(outline));
        }
        let color = color * self.look.face;
        if letter.is_bold {
            around(canvas, 0.012, Vec2::ZERO, premultiplied(color));
        }
        canvas.shape(&lines, clip, |pixel| {
            let place = back.transform_point2(pixel);
            premultiplied(color * self.shade(vec2(0.5, (place.y / 0.7).clamp(0.0, 1.0))))
        });
    }
}

/// The outline of a letter as lines between pixels
fn outlines(font: &FontRef, glyph: GlyphId, matrix: Affine2) -> Vec<(Vec2, Vec2)> {
    struct Pen {
        matrix: Affine2,
        lines: Vec<(Vec2, Vec2)>,
        start: Vec2,
        last: Vec2,
    }
    impl Pen {
        fn to(&mut self, point: Vec2) {
            self.lines.push((self.last, point));
            self.last = point;
        }
        fn curve(&mut self, length: f32, at: impl Fn(f32) -> Vec2) {
            let steps = (length.sqrt() * 0.7).ceil().clamp(1.0, 24.0) as usize;
            (1..=steps).for_each(|step| self.to(at(step as f32 / steps as f32)));
        }
    }
    impl OutlinePen for Pen {
        fn move_to(&mut self, x: f32, y: f32) {
            self.start = self.matrix.transform_point2(vec2(x, y));
            self.last = self.start;
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.to(self.matrix.transform_point2(vec2(x, y)));
        }
        fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
            let (a, b, c) = (self.last, self.matrix.transform_point2(vec2(cx, cy)), self.matrix.transform_point2(vec2(x, y)));
            self.curve(a.distance(b) + b.distance(c), |t| a.lerp(b, t).lerp(b.lerp(c, t), t));
        }
        fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
            let [b, c, d] = [(cx, cy), (dx, dy), (x, y)].map(|(x, y)| self.matrix.transform_point2(vec2(x, y)));
            let a = self.last;
            self.curve(a.distance(b) + b.distance(c) + c.distance(d), |t| {
                let (ab, bc, cd) = (a.lerp(b, t), b.lerp(c, t), c.lerp(d, t));
                ab.lerp(bc, t).lerp(bc.lerp(cd, t), t)
            });
        }
        fn close(&mut self) {
            self.to(self.start);
        }
    }
    let mut pen = Pen { matrix, lines: Vec::new(), start: Vec2::ZERO, last: Vec2::ZERO };
    if let Some(outline) = font.outline_glyphs().get(glyph) {
        let _ = outline.draw(DrawSettings::unhinted(Size::new(1.0), LocationRef::default()), &mut pen);
    }
    pen.lines
}

/// Reads the settings of the component `Text`.
pub fn old_text(value: &Value, resolve: impl Fn(&str) -> Option<AssetId>) -> Style {
    let font = value.at("m_FontData");
    let alignment = font.int("m_Alignment").clamp(0, 8);
    let size = font.float("m_FontSize");
    let style = font.int("m_FontStyle");
    Style {
        font: resolve("m_FontData.m_Font"),
        size,
        sizes: (font.int("m_BestFit") != 0).then(|| (font.float("m_MinSize"), font.float("m_MaxSize"))),
        wraps: font.int("m_HorizontalOverflow") == 0,
        alignment: vec2((alignment % 3) as f32 / 2.0, 1.0 - (alignment / 3) as f32 / 2.0),
        color: color(value.at("m_Color")),
        gradient: None,
        is_bold: style & 1 != 0,
        is_italic: style & 2 != 0,
        is_uppercase: false,
        letter_spacing: 0.0,
        line_spacing: 0.0,
        line_factor: font.get("m_LineSpacing").and_then(Value::as_f32).unwrap_or(1.0),
        is_rich: font.int("m_RichText") != 0,
        drops_lines: font.int("m_VerticalOverflow") == 0,
        margin: Vec4::ZERO,
        sprites: None,
        material: None,
    }
}

/// Reads the settings of the component `TextMeshProUGUI`.
pub fn new_text(value: &Value, resolve: impl Fn(&str) -> Option<AssetId>) -> Style {
    let both = value.int("m_textAlignment");
    let (horizontal, vertical) = match value.get("m_HorizontalAlignment").and_then(Value::as_i64) {
        Some(horizontal) if both == 0xffff || both == 0 => (horizontal, value.int("m_VerticalAlignment")),
        _ => (both & 0xff, both & 0xff00),
    };
    let style = value.int("m_fontStyle");
    let wraps = value.get("m_TextWrappingMode").or_else(|| value.get("m_enableWordWrapping")).and_then(Value::as_i64);
    let gradient = value.at("m_fontColorGradient");
    let corners = ["topLeft", "topRight", "bottomLeft", "bottomRight"].map(|name| color(gradient.at(name)));
    Style {
        font: resolve("m_fontAsset"),
        size: value.float("m_fontSize"),
        sizes: (value.int("m_enableAutoSizing") != 0).then(|| (value.float("m_fontSizeMin"), value.float("m_fontSizeMax"))),
        wraps: matches!(wraps, Some(1 | 2)),
        alignment: vec2(
            if horizontal & 0x22 != 0 {
                0.5
            } else if horizontal & 4 != 0 {
                1.0
            } else {
                0.0
            },
            match vertical {
                0x100 => 1.0,
                0x400 => 0.0,
                _ => 0.5,
            },
        ),
        color: color(value.at("m_fontColor")),
        gradient: (value.int("m_enableVertexGradient") != 0).then_some(corners),
        is_bold: style & 1 != 0,
        is_italic: style & 2 != 0,
        is_uppercase: style & 16 != 0,
        letter_spacing: value.float("m_characterSpacing") * 0.01,
        line_spacing: value.float("m_lineSpacing") * 0.01,
        line_factor: 1.0,
        is_rich: value.int("m_isRichText") != 0,
        drops_lines: false,
        margin: vector(value.at("m_margin")),
        sprites: resolve("m_spriteAsset"),
        material: resolve("m_sharedMaterial"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Style {
        Style {
            font: None,
            size: 20.0,
            sizes: None,
            wraps: true,
            alignment: vec2(0.0, 1.0),
            color: vec4(1.0, 1.0, 1.0, 0.5),
            gradient: None,
            is_bold: false,
            is_italic: false,
            is_uppercase: false,
            letter_spacing: 0.0,
            line_spacing: 0.0,
            line_factor: 1.0,
            is_rich: true,
            drops_lines: false,
            margin: Vec4::ZERO,
            sprites: None,
            material: None,
        }
    }

    fn text(parts: &[Part]) -> String {
        parts.iter().map(|part| part.letter).collect()
    }

    #[test]
    fn tags_change_the_letters_after_them() {
        let parts = parse("a<color=#FF0000>b<size=50%>c</size></color>d<b>e</b><sprite name=\"coin\">", &style());
        assert_eq!(text(&parts), "abcde\u{fffc}");
        assert_eq!(parts[1].color, vec4(1.0, 0.0, 0.0, 0.5), "the text is transparent, so its parts are too");
        assert_eq!((parts[1].size, parts[2].size, parts[3].size), (1.0, 0.5, 1.0));
        assert_eq!(parts[3].color, style().color);
        assert!(parts[4].is_bold && !parts[3].is_bold);
        assert_eq!(parts[5].symbol.as_deref(), Some("coin"));
        // The sizes are absolute, relative to the one before, or relative to the size of the text.
        let sizes: Vec<f32> = parse("<size=40>a<size=+10>b<size=2em>c", &style()).iter().map(|p| p.size).collect();
        assert_eq!(sizes, [2.0, 2.5, 2.0]);
        // Other text can look like a tag.
        assert_eq!(text(&parse("1 < 2 <3> <what>", &style())), "1 < 2 <3> <what>");
        assert_eq!(text(&parse("<b>a</b>", &Style { is_rich: false, ..style() })), "<b>a</b>");
        assert_eq!(text(&parse("a\\nb<br>c", &Style { is_uppercase: true, ..style() })), "A\nB\nC");
    }

    #[test]
    fn colors_have_several_forms() {
        assert_eq!(named_color("#F00"), Some(vec4(1.0, 0.0, 0.0, 1.0)));
        assert_eq!(named_color("\"#0000FF00\""), Some(vec4(0.0, 0.0, 1.0, 0.0)));
        assert_eq!(named_color("yellow"), Some(vec4(1.0, 1.0, 0.0, 1.0)));
        assert_eq!((named_color("#12"), named_color("#ÿÿÿ"), named_color("unknown")), (None, None, None));
    }

    /// Letters with a width of 10, and spaces with a width of 5
    fn letters(text: &str) -> Vec<Letter> {
        let letter = |c: char| Letter {
            what: match c {
                ' ' => What::Space,
                '\n' => What::End,
                _ => What::Nothing,
            },
            size: 10.0,
            color: Vec4::ONE,
            is_bold: false,
            is_italic: false,
            advance: match c {
                ' ' => 5.0,
                '\n' => 0.0,
                _ => 10.0,
            },
            ascent: 8.0,
            descent: -2.0,
            gap: 1.0,
        };
        text.chars().map(letter).collect()
    }

    fn divided(text: &str, width: Option<f32>) -> Vec<String> {
        let characters: Vec<char> = text.chars().collect();
        lines(&letters(text), width).0.iter().map(|line| characters[line.start..line.end].iter().collect()).collect()
    }

    #[test]
    fn lines_end_between_words() {
        assert_eq!(divided("ab cd ef", None), ["ab cd ef"]);
        assert_eq!(divided("ab cd ef", Some(50.0)), ["ab cd", "ef"]);
        assert_eq!(divided("ab\n\ncd", Some(50.0)), ["ab", "", "cd"]);
        assert_eq!(divided("abcdef g", Some(35.0)), ["abc", "def", "g"]);
        // At least one letter is in each line.
        assert_eq!(divided("abc", Some(1.0)), ["a", "b", "c"]);
        assert_eq!(divided("", Some(50.0)), [""]);
        // Spaces at the end do not count.
        assert_eq!(lines(&letters("ab  "), None).size(), vec2(20.0, 10.0));
        assert_eq!(lines(&letters("ab\ncd"), None).size(), vec2(20.0, 21.0));
    }
}
