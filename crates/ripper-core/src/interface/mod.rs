//! Draws the interfaces of a game, which are prefabs and scenes with a canvas, into a picture.
//!
//! `layout.rs` finds the places of the elements, `text.rs` arranges texts, and `paint.rs` draws. This is a preview: things
//! which scripts or shaders of the game do are not visible.

mod layout;
mod paint;
mod text;

use std::collections::HashMap;
use std::sync::Arc;

use glam::{Affine2, Quat, Vec2, Vec3, Vec4, vec2, vec3, vec4};
use rayon::prelude::*;
use ripper_io::{Result, Value, bail};

use crate::class;
use crate::game::{AssetId, Game};
use crate::project::{Project, sprite_texture};
use crate::texture::Image;
use layout::{AspectMode, Constraint, Element, Fit, Group, GroupKind, Padding, Wanted};
use paint::{Canvas, Clip, Rect, nearest, sample};
use text::{Fonts, Style};

/// Pictures are not larger than this in both directions.
const MAX_PIXELS: f32 = 2048.0;

/// What all interfaces of a game have in common
#[derive(Clone, Debug)]
pub struct Settings {
    /// The size of the screen for which the interfaces were made
    screen: Vec2,
    /// Fonts for letters which are missing in other fonts
    fonts: Vec<AssetId>,
    symbols: Option<AssetId>,
}

/// Whether some objects have parts of an interface
pub fn is_interface(game: &Game, objects: &[AssetId]) -> bool {
    objects.iter().any(|&id| matches!(game.class_id(id), class::RECT_TRANSFORM | class::CANVAS))
}

/// Something which can be seen
enum Graphic {
    Image(Box<Picture>),
    Text(String, Box<Style>),
}

struct Picture {
    source: Option<Source>,
    color: Vec4,
    kind: PictureKind,
    keeps_aspect: bool,
    /// How many pixels of the image one unit has
    density: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Sprite(AssetId),
    Texture(AssetId),
}

enum PictureKind {
    Simple,
    Sliced {
        fills_center: bool,
    },
    Tiled {
        fills_center: bool,
    },
    Filled {
        method: i64,
        origin: i64,
        amount: f32,
        is_clockwise: bool,
    },
    /// A part of a texture, which can also be repeated
    Part {
        from: Vec2,
        size: Vec2,
    },
}

/// An image with the settings of its sprite
struct Loaded {
    image: Arc<Image>,
    /// The left, lower, right and upper border, which are not stretched
    border: Vec4,
    /// How many pixels a unit of the world has
    density: f32,
    pivot: Vec2,
    /// Whether the pixels stay visible when the image is enlarged
    is_sharp: bool,
}

/// What an element has besides its place
#[derive(Default)]
struct Look {
    /// Whether the element has a rectangle and not only a place
    is_rect: bool,
    graphic: Option<Graphic>,
    /// Shows its children only where its image is. The image itself can be hidden.
    mask: Option<bool>,
    /// Shows its children only in its rectangle, which can be smaller at each side.
    clip: Option<Vec4>,
    alpha: Option<(f32, bool)>,
    /// Copies of the graphic below it
    shadows: Vec<(Vec2, Vec4)>,
    canvas: Option<Panel>,
    /// The size of the screen for a canvas
    screen: Option<Vec2>,
    density: Option<f32>,
}

#[derive(Clone, Copy, Debug)]
struct Panel {
    is_in_world: bool,
    has_order: bool,
    order: i64,
}

pub(crate) fn color(value: &Value) -> Vec4 {
    if value.get("r").is_none() {
        return Vec4::ONE;
    }
    Vec4::from_array(["r", "g", "b", "a"].map(|name| value.float(name)))
}

pub(crate) fn vector(value: &Value) -> Vec4 {
    Vec4::from_array(["x", "y", "z", "w"].map(|name| value.float(name)))
}

fn pair(value: &Value) -> Vec2 {
    vec2(value.float("x"), value.float("y"))
}

impl Settings {
    /// Looks at all scripts of a game. This is only done once for a project.
    pub fn find(game: &Game) -> Settings {
        let scripts: Vec<(AssetId, bool)> = game
            .assets()
            .collect::<Vec<_>>()
            .into_par_iter()
            .filter(|&id| game.class_id(id) == class::MONO_BEHAVIOUR)
            .filter_map(|id| {
                let script = game.resolve(id.file, game.read_start(id, "m_Script").ok()?.pointer("m_Script"))?;
                let name = &game.script_name(script)?.class;
                (name == "CanvasScaler" || name == "TMP_Settings").then(|| (id, name == "CanvasScaler"))
            })
            .collect();
        let mut result = Settings { screen: vec2(1920.0, 1080.0), fonts: Vec::new(), symbols: None };
        let mut sizes: HashMap<(i64, i64), usize> = HashMap::new();
        for (id, is_scaler) in scripts {
            let Ok(value) = game.read(id) else { continue };
            if is_scaler {
                if let Some(size) = screen_size(&value) {
                    *sizes.entry((size.x as i64, size.y as i64)).or_default() += 1;
                }
                continue;
            }
            let resolve = |pointer| game.resolve(id.file, pointer);
            result.fonts.extend(resolve(value.pointer("m_defaultFontAsset")));
            for font in value.at("m_fallbackFontAssets").items() {
                result.fonts.extend(font.as_pointer().and_then(resolve));
            }
            result.symbols = result.symbols.or(resolve(value.pointer("m_defaultSpriteAsset")));
        }
        if let Some(((x, y), _)) = sizes.into_iter().max_by_key(|&(size, count)| (count, size)) {
            result.screen = vec2(x as f32, y as f32);
        }
        result
    }
}

/// The size of the screen in the settings of a canvas, if the canvas depends on it
fn screen_size(value: &Value) -> Option<Vec2> {
    let size = pair(value.at("m_ReferenceResolution"));
    (value.int("m_UiScaleMode") == 1 && size.min_element() >= 16.0 && size.max_element() <= 16384.0).then_some(size)
}

struct Interface<'a> {
    project: &'a Project,
    settings: &'a Settings,
    elements: Vec<Element>,
    looks: Vec<Look>,
    roots: Vec<usize>,
    images: HashMap<Source, Loaded>,
    fonts: Fonts<'a>,
}

/// Draws the interface of some objects.
pub fn draw(project: &Project, objects: &[AssetId]) -> Result<Image> {
    let settings = project.interface_settings();
    let mut interface = Interface::read(project, settings, objects);
    if interface.roots.is_empty() {
        bail!("there is no interface");
    }
    interface.load_images();
    interface.arrange();
    let image = interface.draw();
    if image.as_ref().is_some_and(|image| image.pixels.chunks_exact(4).any(|pixel| pixel[3] > 0)) {
        return Ok(image.unwrap_or_else(|| Image::new(1, 1)));
    }
    // Many interfaces are invisible until an animation shows them.
    interface.reveal();
    interface.arrange();
    match interface.draw() {
        Some(image) if image.pixels.chunks_exact(4).any(|pixel| pixel[3] > 0) => Ok(image),
        _ => bail!("nothing in this interface can be seen"),
    }
}

impl<'a> Interface<'a> {
    fn read(project: &'a Project, settings: &'a Settings, objects: &[AssetId]) -> Self {
        let game = &*project.game;
        const WANTED: [i32; 6] =
            [class::GAME_OBJECT, class::TRANSFORM, class::RECT_TRANSFORM, class::MONO_BEHAVIOUR, class::CANVAS, class::CANVAS_GROUP];
        let values: Vec<(AssetId, i32, Value)> = objects
            .par_iter()
            .map(|&id| (id, game.class_id(id)))
            .filter(|(_, class_id)| WANTED.contains(class_id))
            .filter_map(|(id, class_id)| Some((id, class_id, game.read(id).ok()?)))
            .collect();
        let mut result = Interface {
            project,
            settings,
            elements: Vec::new(),
            looks: Vec::new(),
            roots: Vec::new(),
            images: HashMap::new(),
            fonts: Fonts::new(project, settings.fonts.clone(), settings.symbols),
        };
        // The number of the element for each object and each transform
        let (mut by_object, mut by_transform) = (HashMap::new(), HashMap::new());
        let mut transforms = Vec::new();
        for (id, class_id, value) in &values {
            if matches!(*class_id, class::TRANSFORM | class::RECT_TRANSFORM) {
                by_transform.insert(*id, transforms.len());
                by_object.extend(game.resolve(id.file, value.pointer("m_GameObject")).map(|object| (object, transforms.len())));
                transforms.push((*id, value));
                result.elements.push(read_place(value, *class_id == class::RECT_TRANSFORM));
                result.looks.push(Look { is_rect: *class_id == class::RECT_TRANSFORM, ..Look::default() });
            }
        }
        for (index, (id, value)) in transforms.iter().enumerate() {
            let find = |pointer| game.resolve(id.file, pointer).and_then(|id| by_transform.get(&id)).copied();
            result.elements[index].parent = find(value.pointer("m_Father"));
            let children = value.at("m_Children").items().iter();
            result.elements[index].children = children.filter_map(|c| find(c.as_pointer()?)).filter(|&c| c != index).collect();
        }
        for (id, class_id, value) in &values {
            if *class_id == class::GAME_OBJECT {
                if let Some(&index) = by_object.get(id) {
                    result.elements[index].is_active = value.int("m_IsActive") != 0;
                }
                continue;
            }
            let object = game.resolve(id.file, value.pointer("m_GameObject"));
            let Some(&index) = object.and_then(|object| by_object.get(&object)) else { continue };
            if value.get("m_Enabled").and_then(Value::as_i64) == Some(0) {
                continue;
            }
            match *class_id {
                class::CANVAS => {
                    result.looks[index].canvas = Some(Panel {
                        is_in_world: value.int("m_RenderMode") == 2,
                        has_order: value.int("m_OverrideSorting") != 0,
                        order: value.int("m_SortingOrder") + (value.int("m_SortingLayerID") != 0) as i64,
                    });
                }
                class::CANVAS_GROUP => {
                    result.looks[index].alpha = Some((value.float("m_Alpha"), value.int("m_IgnoreParentGroups") != 0));
                }
                class::MONO_BEHAVIOUR => result.read_script(index, *id, value),
                _ => {}
            }
        }
        // The marks of switches which are off
        for (id, class_id, value) in &values {
            if *class_id == class::MONO_BEHAVIOUR && value.get("m_IsOn").and_then(Value::as_i64) == Some(0) {
                let mark = game
                    .resolve(id.file, value.pointer("graphic"))
                    .and_then(|mark| game.read_start(mark, "m_GameObject").ok().map(|v| (mark, v)));
                let object = mark.and_then(|(mark, value)| game.resolve(mark.file, value.pointer("m_GameObject")));
                if let Some(&index) = object.and_then(|object| by_object.get(&object)) {
                    result.looks[index].graphic = None;
                }
            }
        }
        result.roots = result.find_roots();
        result
    }

    /// The elements which are not in other elements: the canvases of the screen, or parts which the game puts into one.
    fn find_roots(&self) -> Vec<usize> {
        let is_top = |&index: &usize| {
            let parent = self.elements[index].parent;
            self.looks[index].is_rect && !parent.is_some_and(|parent| self.looks[parent].is_rect)
        };
        let tops: Vec<usize> = (0..self.elements.len()).filter(is_top).collect();
        let with_canvas = |can_be_in_world: bool| {
            let is_wanted = |panel: Panel| can_be_in_world || !panel.is_in_world;
            tops.iter().copied().filter(|&i| self.looks[i].canvas.is_some_and(is_wanted)).collect::<Vec<_>>()
        };
        [with_canvas(false), with_canvas(true)].into_iter().find(|found| !found.is_empty()).unwrap_or(tops)
    }

    /// Reads a component by its fields. This way it does not matter if a game has classes of its own, which are based on the
    /// ones of Unity.
    fn read_script(&mut self, index: usize, id: AssetId, value: &Value) {
        let game = &*self.project.game;
        let resolve = |path: &str| game.resolve(id.file, value.pointer(path));
        let has = |name: &str| value.get(name).is_some();
        let class_name = || {
            let script = resolve("m_Script").and_then(|script| game.script_name(script));
            script.map(|name| name.class.clone()).unwrap_or_default()
        };
        let (element, look) = (&mut self.elements[index], &mut self.looks[index]);
        if has("m_text") && has("m_fontAsset") {
            let style = text::new_text(value, resolve);
            look.graphic = Some(Graphic::Text(value.str("m_text").to_owned(), Box::new(style)));
        } else if has("m_FontData") && has("m_Text") {
            look.graphic = Some(Graphic::Text(value.str("m_Text").to_owned(), Box::new(text::old_text(value, resolve))));
        } else if has("m_Sprite") && has("m_FillMethod") {
            let fills_center = value.int("m_FillCenter") != 0;
            let kind = match value.int("m_Type") {
                1 => PictureKind::Sliced { fills_center },
                2 => PictureKind::Tiled { fills_center },
                3 => PictureKind::Filled {
                    method: value.int("m_FillMethod"),
                    origin: value.int("m_FillOrigin"),
                    amount: value.float("m_FillAmount"),
                    is_clockwise: value.int("m_FillClockwise") != 0,
                },
                _ => PictureKind::Simple,
            };
            look.graphic = Some(Graphic::Image(Box::new(Picture {
                source: resolve("m_Sprite").map(Source::Sprite),
                color: color(value.at("m_Color")),
                kind,
                keeps_aspect: value.int("m_PreserveAspect") != 0,
                density: value.get("m_PixelsPerUnitMultiplier").and_then(Value::as_f32).unwrap_or(1.0).max(0.01),
            })));
        } else if has("m_Texture") && has("m_UVRect") {
            let part = ["x", "y", "width", "height"].map(|name| value.at("m_UVRect").float(name));
            look.graphic = Some(Graphic::Image(Box::new(Picture {
                source: resolve("m_Texture").filter(|&id| game.class_id(id) == class::TEXTURE_2D).map(Source::Texture),
                color: color(value.at("m_Color")),
                kind: PictureKind::Part { from: vec2(part[0], part[1]), size: vec2(part[2], part[3]) },
                keeps_aspect: false,
                density: 1.0,
            })));
        } else if has("m_ReferenceResolution") {
            look.screen = screen_size(value);
            look.density = Some(value.float("m_ReferencePixelsPerUnit")).filter(|&d| d > 0.0);
        } else if has("m_ChildForceExpandWidth") || has("m_CellSize") {
            let side = |name: &str| value.at("m_Padding").float(name);
            let padding = Padding { left: side("m_Left"), right: side("m_Right"), top: side("m_Top"), bottom: side("m_Bottom") };
            let alignment = value.int("m_ChildAlignment").clamp(0, 8);
            let flags = |start: &str| ["Width", "Height"].map(|end| value.int(&format!("{start}{end}")) != 0);
            let kind = if has("m_CellSize") {
                let count = value.int("m_ConstraintCount").max(1) as usize;
                GroupKind::Grid {
                    cell: pair(value.at("m_CellSize")),
                    spacing: pair(value.at("m_Spacing")),
                    corner: value.int("m_StartCorner"),
                    is_vertical: value.int("m_StartAxis") == 1,
                    constraint: match value.int("m_Constraint") {
                        1 => Constraint::Columns(count),
                        2 => Constraint::Rows(count),
                        _ => Constraint::Flexible,
                    },
                }
            } else {
                GroupKind::Line {
                    is_vertical: class_name().contains("Vertical"),
                    spacing: value.float("m_Spacing"),
                    controls: flags("m_ChildControl"),
                    expands: flags("m_ChildForceExpand"),
                    uses_scale: flags("m_ChildScale"),
                    is_reversed: value.int("m_ReverseArrangement") != 0,
                }
            };
            let alignment = vec2((alignment % 3) as f32 / 2.0, (alignment / 3) as f32 / 2.0);
            element.group = Some(Group { padding, alignment, kind });
        } else if has("m_HorizontalFit") && has("m_VerticalFit") {
            element.fit = ["m_HorizontalFit", "m_VerticalFit"].map(|name| match value.int(name) {
                1 => Fit::Min,
                2 => Fit::Preferred,
                _ => Fit::None,
            });
        } else if has("m_AspectMode") {
            let mode = match value.int("m_AspectMode") {
                1 => Some(AspectMode::WidthControlsHeight),
                2 => Some(AspectMode::HeightControlsWidth),
                3 => Some(AspectMode::FitInParent),
                4 => Some(AspectMode::EnvelopeParent),
                _ => None,
            };
            element.aspect = mode.map(|mode| (mode, value.float("m_AspectRatio")));
        } else if has("m_IgnoreLayout") {
            let size = |name: &str| vec2(value.float(&format!("m_{name}Width")), value.float(&format!("m_{name}Height")));
            element.wanted = Some(Wanted {
                is_ignored: value.int("m_IgnoreLayout") != 0,
                min: size("Min"),
                preferred: size("Preferred"),
                flexible: size("Flexible"),
                priority: value.get("m_LayoutPriority").and_then(Value::as_i64).unwrap_or(1),
            });
        } else if has("m_ShowMaskGraphic") {
            look.mask = Some(value.int("m_ShowMaskGraphic") != 0);
        } else if has("m_EffectColor") && has("m_EffectDistance") {
            let (distance, color) = (pair(value.at("m_EffectDistance")), color(value.at("m_EffectColor")));
            if class_name().contains("Outline") {
                for (x, y) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
                    look.shadows.push((distance * vec2(x, y), color));
                }
            } else {
                look.shadows.push((distance, color));
            }
        } else if class_name() == "RectMask2D" {
            look.clip = Some(vector(value.at("m_Padding")));
        }
    }

    /// Reads all images at the same time.
    fn load_images(&mut self) {
        let mut sources: Vec<Source> = Vec::new();
        for look in &self.looks {
            if let Some(Graphic::Image(picture)) = &look.graphic {
                sources.extend(picture.source.filter(|source| !sources.contains(source)));
            }
        }
        let project = self.project;
        // Games with large pixels do not mix them.
        let is_sharp = |texture: Option<AssetId>| {
            let settings = texture.and_then(|id| project.game.read_start(id, "m_TextureSettings").ok());
            settings.is_some_and(|value| value.at("m_TextureSettings").get("m_FilterMode").and_then(Value::as_i64) == Some(0))
        };
        let load = |source: Source| {
            Some(match source {
                Source::Texture(id) => Loaded {
                    image: project.texture(id).ok()?,
                    border: Vec4::ZERO,
                    density: 100.0,
                    pivot: Vec2::splat(0.5),
                    is_sharp: is_sharp(Some(id)),
                },
                Source::Sprite(id) => {
                    let value = project.game.read(id).ok()?;
                    Loaded {
                        image: Arc::new(project.sprite(id).ok()?),
                        border: vector(value.at("m_Border")),
                        density: value.float("m_PixelsToUnits").max(0.01),
                        pivot: value.get("m_Pivot").map_or(Vec2::splat(0.5), pair),
                        is_sharp: is_sharp(sprite_texture(&project.game, id, &value)),
                    }
                }
            })
        };
        self.images = sources.into_par_iter().filter_map(|source| Some((source, load(source)?))).collect();
    }

    /// How many pixels a unit of the world has in the canvas of an element
    fn density(&self, index: usize) -> f32 {
        let mut next = Some(index);
        for _ in 0..1000 {
            let Some(index) = next else { break };
            if let Some(density) = self.looks[index].density {
                return density;
            }
            next = self.elements[index].parent;
        }
        100.0
    }

    /// The best size of an image or text
    fn content_size(&self, index: usize, axis: usize, width: f32) -> f32 {
        match &self.looks[index].graphic {
            Some(Graphic::Text(text, style)) => {
                let width = if axis == 0 { f32::INFINITY } else { width };
                self.fonts.measure(text, style, width)[axis]
            }
            Some(Graphic::Image(picture)) => {
                let Some(loaded) = picture.source.and_then(|source| self.images.get(&source)) else { return 0.0 };
                let scale = loaded.density / self.density(index) * picture.density;
                match picture.kind {
                    PictureKind::Sliced { .. } | PictureKind::Tiled { .. } => (loaded.border[axis] + loaded.border[axis + 2]) / scale,
                    _ => [loaded.image.width, loaded.image.height][axis] as f32 / scale,
                }
            }
            None => 0.0,
        }
    }

    fn arrange(&mut self) {
        let mut elements = self.elements.clone();
        for &root in &self.roots {
            let look = &self.looks[root];
            let mut space = look.screen.unwrap_or(self.settings.screen);
            if let Some(panel) = look.canvas {
                let element = &mut elements[root];
                let is_stretched = element.is_stretched();
                // The place of a canvas on the screen is not stored in files.
                (element.position, element.rotation, element.scale) = (Vec2::ZERO, Quat::IDENTITY, Vec3::ONE);
                (element.anchor_min, element.anchor_max) = (Vec2::splat(0.5), Vec2::splat(0.5));
                // Canvases which the game puts into another one are stored like this too, but they fill the screen.
                if panel.is_in_world && !is_stretched && element.size_delta.min_element() > 0.0 {
                    space = element.size_delta;
                }
                (element.size_delta, element.pivot) = (space, Vec2::splat(0.5));
            } else if look.graphic.is_some() {
                // Members of layout groups are stored without a size.
                for axis in 0..2 {
                    let element = &elements[root];
                    let is_point = element.anchor_min[axis] == element.anchor_max[axis] && element.fit[axis] == Fit::None;
                    if is_point && element.size_delta[axis] <= 0.0 {
                        let size = self.content_size(root, axis, f32::INFINITY);
                        elements[root].size_delta[axis] = if size > 0.0 { size } else { 100.0 };
                    }
                }
            }
            layout::arrange(&mut elements, root, space, &|index, axis, width| self.content_size(index, axis, width));
        }
        self.elements = elements;
    }

    /// Shows what is invisible because of its alpha or its scale.
    fn reveal(&mut self) {
        for (element, look) in self.elements.iter_mut().zip(&mut self.looks) {
            if let Some((alpha, _)) = look.alpha.as_mut().filter(|(alpha, _)| *alpha < 0.05) {
                *alpha = 1.0;
            }
            if element.scale.truncate().abs().min_element() < 1e-3 {
                element.scale = Vec3::ONE;
            }
        }
    }

    /// The part of the interface which is worth to be shown: the screen, or a small element with everything around it
    fn view(&self) -> Rect {
        let mut result: Option<Rect> = None;
        let mut add = |rect: Rect| {
            result = Some(result.map_or(rect, |all| Rect { min: all.min.min(rect.min), max: all.max.max(rect.max) }));
        };
        for &root in &self.roots {
            let element = &self.elements[root];
            let is_screen = self.looks[root].canvas.is_some() || element.is_stretched();
            let matrix = if is_screen { element.matrix() } else { Affine2::from_mat2(element.matrix().matrix2) };
            add(element.rect().moved(matrix));
            if !is_screen {
                self.visit(root, matrix, &mut |index, matrix| {
                    if self.looks[index].graphic.is_some() {
                        add(self.elements[index].rect().moved(matrix));
                    }
                });
            }
        }
        result.unwrap_or_default()
    }

    /// Calls a function for an element and all below it which are active.
    fn visit(&self, index: usize, matrix: Affine2, function: &mut dyn FnMut(usize, Affine2)) {
        function(index, matrix);
        for &child in &self.elements[index].children {
            if self.elements[child].is_active {
                self.visit(child, matrix * self.elements[child].matrix(), function);
            }
        }
    }

    fn draw(&self) -> Option<Image> {
        let view = self.view();
        let size = view.size().min(Vec2::splat(MAX_PIXELS * 4.0));
        if !(size.min_element() >= 1.0 && size.is_finite()) {
            return None;
        }
        let largest = size.max_element();
        // Small elements are drawn larger, so that their texts can be read.
        let scale = (MAX_PIXELS / largest).min(if largest < 500.0 { 2.0 } else { 1.0 });
        let pixels = (size * scale).ceil();
        let mut canvas = Canvas::new(pixels.x as usize, pixels.y as usize);
        // The vertical axis of pixels points down.
        let to_pixels = Affine2::from_scale_angle_translation(vec2(scale, -scale), 0.0, vec2(-view.min.x, view.max.y) * scale);
        let whole = canvas.whole();
        let mut waiting: Vec<Job> = Vec::new();
        for &root in &self.roots {
            let element = &self.elements[root];
            // Interfaces which are hidden as a whole are shown, if there is nothing else.
            if !element.is_active && self.roots.iter().any(|&other| self.elements[other].is_active) {
                continue;
            }
            let is_screen = self.looks[root].canvas.is_some() || element.is_stretched();
            let matrix = if is_screen { element.matrix() } else { Affine2::from_mat2(element.matrix().matrix2) };
            let order = self.looks[root].canvas.map_or(0, |canvas| canvas.order);
            waiting.push(Job { order, index: root, matrix: to_pixels * matrix, alpha: 1.0, clip: whole.clone() });
        }
        while let Some(next) = (0..waiting.len()).min_by_key(|&i| waiting[i].order) {
            let job = waiting.remove(next);
            self.draw_element(&mut canvas, job, &mut waiting);
        }
        Some(canvas.into_image())
    }

    fn draw_element(&self, canvas: &mut Canvas, job: Job, later: &mut Vec<Job>) {
        let Job { order, index, matrix, mut alpha, mut clip } = job;
        let (element, look) = (&self.elements[index], &self.looks[index]);
        if let Some((own, ignores_parents)) = look.alpha {
            alpha = if ignores_parents { own } else { alpha * own };
        }
        if alpha <= 0.001 || element.scale.x == 0.0 || element.scale.y == 0.0 {
            return;
        }
        let rect = element.rect();
        if look.mask != Some(false) {
            let tint = vec4(1.0, 1.0, 1.0, alpha);
            self.draw_graphic(canvas, index, matrix, rect, &clip, tint, false);
        }
        if look.mask.is_some() && look.graphic.is_some() {
            let mut shape = Canvas::new(canvas.width, canvas.height);
            self.draw_graphic(&mut shape, index, matrix, rect, &clip, Vec4::ONE, true);
            clip = Clip { mask: Some(Arc::new(shape.into_mask())), ..clip };
        }
        if let Some(padding) = look.clip {
            let rect = Rect { min: rect.min + padding.truncate().truncate(), max: rect.max - vec2(padding.z, padding.w) };
            let rect = rect.moved(matrix);
            clip = clip.within(rect.min, rect.max);
        }
        for &child in &element.children {
            if !self.elements[child].is_active {
                continue;
            }
            let job = Job { order, index: child, matrix: matrix * self.elements[child].matrix(), alpha, clip: clip.clone() };
            match self.looks[child].canvas {
                Some(panel) if panel.has_order && panel.order > order => later.push(Job { order: panel.order, ..job }),
                _ => self.draw_element(canvas, job, later),
            }
        }
    }

    /// Draws an image or text with its shadows. For masks, only the shape counts and not the color.
    #[allow(clippy::too_many_arguments)]
    fn draw_graphic(&self, canvas: &mut Canvas, index: usize, matrix: Affine2, rect: Rect, clip: &Clip, tint: Vec4, is_mask: bool) {
        let look = &self.looks[index];
        match &look.graphic {
            Some(Graphic::Text(text, style)) => {
                let arranged = self.fonts.arrange(text, style, rect);
                for &(moved, color) in &look.shadows {
                    arranged.draw(canvas, clip, matrix * Affine2::from_translation(moved), tint, Some(color));
                }
                arranged.draw(canvas, clip, matrix, tint, None);
            }
            Some(Graphic::Image(picture)) => {
                let loaded = picture.source.and_then(|source| self.images.get(&source));
                if picture.source.is_some() && loaded.is_none() {
                    // A white rectangle would hide more than a missing image.
                    return;
                }
                let color = if is_mask { Vec4::ONE.with_w(if picture.color.w > 0.0 { 1.0 } else { 0.0 }) } else { picture.color * tint };
                if color.w <= 0.0 {
                    return;
                }
                let density = loaded.map_or(1.0, |l| l.density) / self.density(index) * picture.density;
                for &(moved, shadow) in &look.shadows {
                    let color = shadow.truncate().extend(shadow.w * color.w);
                    draw_picture(canvas, picture, loaded, density, matrix * Affine2::from_translation(moved), rect, clip, color, true);
                }
                draw_picture(canvas, picture, loaded, density, matrix, rect, clip, color, false);
            }
            None => {}
        }
    }
}

/// An element which has to be drawn
struct Job {
    order: i64,
    index: usize,
    matrix: Affine2,
    alpha: f32,
    clip: Clip,
}

fn read_place(value: &Value, is_rect: bool) -> Element {
    let three = |name: &str| vec3(value.float(&format!("{name}.x")), value.float(&format!("{name}.y")), value.float(&format!("{name}.z")));
    let rotation = Quat::from_vec4(vector(value.at("m_LocalRotation")));
    let mut result = Element {
        rotation: if rotation.length_squared() > 1e-6 { rotation.normalize() } else { Quat::IDENTITY },
        scale: three("m_LocalScale"),
        ..Element::default()
    };
    if is_rect {
        result.anchor_min = pair(value.at("m_AnchorMin"));
        result.anchor_max = pair(value.at("m_AnchorMax"));
        result.position = pair(value.at("m_AnchoredPosition"));
        result.size_delta = pair(value.at("m_SizeDelta"));
        result.pivot = pair(value.at("m_Pivot"));
    } else {
        result.position = three("m_LocalPosition").truncate();
    }
    result
}

/// Draws an image into a rectangle. For shadows, only the shape of the image counts.
#[allow(clippy::too_many_arguments)]
fn draw_picture(
    canvas: &mut Canvas,
    picture: &Picture,
    loaded: Option<&Loaded>,
    density: f32,
    matrix: Affine2,
    mut rect: Rect,
    clip: &Clip,
    color: Vec4,
    is_shadow: bool,
) {
    let color = (color.truncate() * color.w).extend(color.w);
    let Some(loaded) = loaded else {
        // Without an image, it is a rectangle with a color. The settings for images are not used then.
        canvas.rectangle(matrix, rect, clip, |_| color);
        return;
    };
    let image = &*loaded.image;
    let extent = vec2(image.width as f32, image.height as f32);
    let is_plain = matches!(picture.kind, PictureKind::Simple | PictureKind::Filled { .. });
    if picture.keeps_aspect && is_plain && rect.size().min_element() > 0.0 {
        let (size, wanted) = (rect.size(), extent.x / extent.y);
        let fitted = if wanted > size.x / size.y { vec2(size.x, size.x / wanted) } else { vec2(size.y * wanted, size.y) };
        rect.min += (size - fitted) * loaded.pivot;
        rect.max = rect.min + fitted;
    }
    let size = rect.size();
    if size.min_element() <= 0.0 {
        return;
    }
    // How many pixels of the picture one unit has
    let pixels = vec2(matrix.matrix2.x_axis.length(), matrix.matrix2.y_axis.length()).max(Vec2::splat(1e-6));
    let paint = |place: Vec2, footprint: Vec2| {
        let pixel = if loaded.is_sharp { nearest(image, place, footprint) } else { sample(image, place, footprint) };
        if is_shadow { color * pixel.w } else { pixel * color }
    };
    match &picture.kind {
        PictureKind::Part { from, size: part } => {
            let footprint = (extent * *part / size / pixels).abs();
            canvas.rectangle(matrix, rect, clip, |point| {
                let place = *from + (point - rect.min) / size * *part;
                // Images are repeated outside of their borders.
                let place = if place.cmplt(Vec2::ZERO).any() || place.cmpgt(Vec2::ONE).any() { place - place.floor() } else { place };
                paint(place * extent, footprint)
            });
        }
        PictureKind::Sliced { fills_center } | PictureKind::Tiled { fills_center } => {
            let is_tiled = matches!(picture.kind, PictureKind::Tiled { .. });
            let border = loaded.border;
            let (low, high) = (vec2(border.x, border.y), vec2(border.z, border.w));
            // The borders get smaller if there is not enough space for them.
            let needed = (low + high) / density;
            let shrink = (size / needed.max(Vec2::splat(1e-6))).min(Vec2::ONE);
            let (near, far) = (low / density * shrink, high / density * shrink);
            let middle = (extent - low - high).max(Vec2::ZERO);
            let along = |point: f32, axis: usize| -> (f32, bool, f32) {
                let length = size[axis];
                if point < near[axis] {
                    (point / near[axis] * low[axis], false, low[axis] / near[axis])
                } else if point > length - far[axis] {
                    (extent[axis] - (length - point) / far[axis] * high[axis], false, high[axis] / far[axis])
                } else if is_tiled {
                    let tile = (middle[axis] / density).max(1e-3);
                    (low[axis] + (point - near[axis]).rem_euclid(tile) * density, true, density)
                } else {
                    let space = (length - near[axis] - far[axis]).max(1e-6);
                    (low[axis] + (point - near[axis]) / space * middle[axis], true, middle[axis] / space)
                }
            };
            let has_border = border.max_element() > 0.0;
            canvas.rectangle(matrix, rect, clip, |point| {
                let point = point - rect.min;
                let (x, is_middle_x, step_x) = along(point.x, 0);
                let (y, is_middle_y, step_y) = along(point.y, 1);
                if has_border && !fills_center && is_middle_x && is_middle_y {
                    return Vec4::ZERO;
                }
                paint(vec2(x, y), vec2(step_x, step_y) / pixels)
            });
        }
        kind => {
            let footprint = extent / size / pixels;
            canvas.rectangle(matrix, rect, clip, |point| {
                let place = (point - rect.min) / size;
                if let PictureKind::Filled { method, origin, amount, is_clockwise } = kind {
                    if !is_filled(place, *method, *origin, *amount, *is_clockwise) {
                        return Vec4::ZERO;
                    }
                }
                paint(place * extent, footprint)
            });
        }
    }
}

/// Whether a place (from 0 to 1) belongs to the visible part of an image which is filled step by step
fn is_filled(place: Vec2, method: i64, origin: i64, amount: f32, is_clockwise: bool) -> bool {
    if amount >= 1.0 || amount <= 0.0 {
        return amount >= 1.0;
    }
    // The center of the turn, and the angles between which the image is, in quarters of a circle from the right side
    let (center, first, count) = match (method, origin) {
        (0, 0) => return place.x <= amount,
        (0, _) => return 1.0 - place.x <= amount,
        (1, 0) => return place.y <= amount,
        (1, _) => return 1.0 - place.y <= amount,
        (2, 0) => (vec2(0.0, 0.0), 0.0, 1.0),
        (2, 1) => (vec2(0.0, 1.0), 3.0, 1.0),
        (2, 2) => (vec2(1.0, 1.0), 2.0, 1.0),
        (2, _) => (vec2(1.0, 0.0), 1.0, 1.0),
        (3, 0) => (vec2(0.5, 0.0), 0.0, 2.0),
        (3, 1) => (vec2(0.0, 0.5), 3.0, 2.0),
        (3, 2) => (vec2(0.5, 1.0), 2.0, 2.0),
        (3, _) => (vec2(1.0, 0.5), 1.0, 2.0),
        (_, 0) => (vec2(0.5, 0.5), 3.0, 4.0),
        (_, 1) => (vec2(0.5, 0.5), 0.0, 4.0),
        (_, 2) => (vec2(0.5, 0.5), 1.0, 4.0),
        _ => (vec2(0.5, 0.5), 2.0, 4.0),
    };
    let mut from_center = place - center;
    if count == 2.0 {
        // Each half is a square for the angles.
        from_center *= if center.x == 0.5 { vec2(2.0, 1.0) } else { vec2(1.0, 2.0) };
    }
    let quarters = from_center.to_angle() / std::f32::consts::FRAC_PI_2;
    let turned = (quarters - first).rem_euclid(4.0) / count;
    (if is_clockwise { 1.0 - turned } else { turned }) <= amount
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_filled_step_by_step() {
        let (left, right) = (vec2(0.1, 0.5), vec2(0.9, 0.5));
        assert!(is_filled(left, 0, 0, 0.5, true) && !is_filled(right, 0, 0, 0.5, true));
        assert!(!is_filled(left, 0, 1, 0.5, true) && is_filled(right, 0, 1, 0.5, true));
        // A clock which starts at the top
        let (first, last) = (vec2(0.6, 0.9), vec2(0.4, 0.9));
        assert!(is_filled(first, 4, 2, 0.25, true) && !is_filled(last, 4, 2, 0.25, true));
        assert!(!is_filled(first, 4, 2, 0.25, false) && is_filled(last, 4, 2, 0.25, false));
        // Half a circle over the lower side, from the left
        assert!(is_filled(vec2(0.1, 0.1), 3, 0, 0.3, true) && !is_filled(vec2(0.9, 0.1), 3, 0, 0.3, true));
    }

    #[test]
    fn borders_of_images_keep_their_size() {
        // An image with a red border of one pixel around a green center
        let mut image = Image::new(4, 4);
        for (index, pixel) in image.pixels.chunks_exact_mut(4).enumerate() {
            let is_border = [index % 4, index / 4].iter().any(|&i| i == 0 || i == 3);
            pixel.copy_from_slice(if is_border { &[255, 0, 0, 255] } else { &[0, 255, 0, 255] });
        }
        let loaded = Loaded { image: Arc::new(image), border: Vec4::ONE, density: 1.0, pivot: Vec2::splat(0.5), is_sharp: true };
        let kind = PictureKind::Sliced { fills_center: true };
        let picture = Picture { source: None, color: Vec4::ONE, kind, keeps_aspect: false, density: 1.0 };
        let mut canvas = Canvas::new(40, 20);
        let (rect, clip) = (Rect { min: Vec2::ZERO, max: vec2(40.0, 20.0) }, canvas.whole());
        draw_picture(&mut canvas, &picture, Some(&loaded), 0.5, Affine2::IDENTITY, rect, &clip, Vec4::ONE, false);
        let image = canvas.into_image();
        let pixel = |x: usize, y: usize| &image.pixels[(y * 40 + x) * 4..][..3];
        assert_eq!((pixel(0, 10), pixel(39, 10), pixel(20, 0)), (&[255, 0, 0][..], &[255, 0, 0][..], &[255, 0, 0][..]));
        assert_eq!((pixel(4, 10), pixel(35, 4), pixel(20, 10)), (&[0, 255, 0][..], &[0, 255, 0][..], &[0, 255, 0][..]));
    }
}
