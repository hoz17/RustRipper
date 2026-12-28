//! Shows meshes, prefabs and scenes in three dimensions.

use std::collections::HashMap;
use std::mem::size_of_val;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Sense, Ui, Vec2, vec2};
use eframe::egui_glow::{self, glow};
use glam::{Mat4, Vec3};
use glow::HasContext;
use ripper_core::model::{Model, ModelImages, SurfaceImage};

use crate::language::{Words, number};
use crate::preferences::ViewOptions;
use crate::theme::Palette;

pub struct ModelView {
    camera: Camera,
    triangles: usize,
    points: usize,
    size: Vec3,
    options: Options,
    renderer: Arc<Mutex<Renderer>>,
}

#[derive(Clone, Copy)]
struct Options {
    is_wireframe: bool,
    has_textures: bool,
    has_grid: bool,
}

struct Camera {
    yaw: f32,
    pitch: f32,
    distance: f32,
    center: Vec3,
    radius: f32,
}

impl Camera {
    fn around(min: Vec3, max: Vec3) -> Self {
        // The front of flat things, such as sprites, is seen from behind the z axis.
        let size = max - min;
        let is_flat = size.z < size.x.max(size.y) * 0.05;
        let (yaw, pitch) = if is_flat { (0.0, 0.0) } else { (0.6, 0.35) };
        let radius = (size.length() / 2.0).max(1e-4);
        Self { yaw, pitch, distance: radius * 2.6, center: (min + max) / 2.0, radius }
    }

    fn direction(&self) -> Vec3 {
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        Vec3::new(sin_yaw * cos_pitch, sin_pitch, -cos_yaw * cos_pitch)
    }

    /// Unity has a left-handed coordinate system.
    fn view(&self) -> Mat4 {
        glam::camera::lh::view::look_at_mat4(self.center + self.direction() * self.distance, self.center, Vec3::Y)
    }

    fn projection(&self, aspect: f32) -> Mat4 {
        let near = (self.distance - self.radius * 2.0).max(self.distance * 0.01);
        glam::camera::lh::proj::opengl::perspective(0.8, aspect.max(0.01), near, self.distance + self.radius * 4.0)
    }

    /// Turns the model like a ball under the pointer: its front follows the drag, so the camera goes the other way.
    fn turn(&mut self, drag: Vec2) {
        self.yaw -= drag.x * 0.008;
        self.pitch = (self.pitch + drag.y * 0.008).clamp(-1.55, 1.55);
    }

    /// Moves the model with the pointer.
    fn shift(&mut self, drag: Vec2, height: f32) {
        let forward = -self.direction();
        let right = Vec3::Y.cross(forward).normalize_or_zero();
        let up = forward.cross(right);
        let scale = self.distance * 0.85 / height.max(1.0);
        self.center += (up * drag.y - right * drag.x) * scale;
    }

    fn handle_input(&mut self, ui: &Ui, response: &egui::Response) {
        let drag = response.drag_delta();
        if response.dragged_by(egui::PointerButton::Primary) && !ui.input(|i| i.modifiers.shift) {
            self.turn(drag);
        } else if drag != Vec2::ZERO {
            self.shift(drag, response.rect.height());
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta().y);
            self.distance = (self.distance * (-scroll / 400.0).exp()).clamp(self.radius * 0.02, self.radius * 50.0);
        }
    }
}

impl ModelView {
    pub fn new(model: Model, images: ModelImages) -> Self {
        let (min, max) = model.bounds();
        Self {
            camera: Camera::around(min, max),
            triangles: model.triangle_count(),
            points: model.meshes.iter().map(|m| m.positions.len()).sum(),
            size: max - min,
            options: Options { is_wireframe: false, has_textures: true, has_grid: true },
            renderer: Arc::new(Mutex::new(Renderer { source: Some((model, images)), objects: None, bounds: (min, max) })),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, palette: &Palette, words: Words, view_options: &mut ViewOptions) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.options.has_textures, words.pick("Textures", "Texture"));
            ui.checkbox(&mut self.options.is_wireframe, words.pick("Wireframe", "Khung dây"));
            ui.checkbox(&mut view_options.has_grid, words.pick("Grid", "Lưới"));
            if ui.button(words.pick("Reset view", "Đặt lại góc nhìn")).clicked() {
                let bounds = self.renderer.lock().unwrap().bounds;
                self.camera = Camera::around(bounds.0, bounds.1);
            }
            let Vec3 { x, y, z } = self.size;
            let texts = words.pick(["triangles", "vertices"], ["tam giác", "đỉnh"]);
            ui.weak(format!("{} {} · {} {} · {x:.2} × {y:.2} × {z:.2}", number(self.triangles), texts[0], number(self.points), texts[1]));
        });
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        self.camera.handle_input(ui, &response);
        ui.painter().rect_filled(rect, 6.0, palette.panel);
        let (view, projection) = (self.camera.view(), self.camera.projection(rect.width() / rect.height().max(1.0)));
        self.options.has_grid = view_options.has_grid;
        let (renderer, options) = (self.renderer.clone(), self.options);
        let line_color = palette.muted.to_normalized_gamma_f32();
        let callback = egui_glow::CallbackFn::new(move |_, painter| {
            // SAFETY: egui makes the context current before it calls this.
            unsafe { renderer.lock().unwrap().paint(painter.gl(), view, projection, options, line_color) }
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(callback) });
        let help =
            words.pick("Drag to turn · right button to move · wheel to zoom", "Kéo để xoay · chuột phải để di chuyển · lăn để phóng to");
        ui.painter().text(
            rect.left_bottom() + vec2(12.0, -10.0),
            egui::Align2::LEFT_BOTTOM,
            help,
            egui::FontId::proportional(11.5),
            palette.muted,
        );
    }
}

/// Creates the objects on the graphics card when the model is painted first.
struct Renderer {
    source: Option<(Model, ModelImages)>,
    objects: Option<Objects>,
    bounds: (Vec3, Vec3),
}

struct Objects {
    gl: Arc<glow::Context>,
    program: glow::Program,
    meshes: Vec<(glow::VertexArray, [glow::Buffer; 2], Vec<std::ops::Range<u32>>)>,
    draws: Vec<ripper_core::model::Draw>,
    textures: HashMap<SurfaceImage, glow::Texture>,
    grid: (glow::VertexArray, glow::Buffer, i32),
}

const VERTEX: &str = "
in vec3 position; in vec3 normal; in vec2 uv; in vec3 point_color;
uniform mat4 model; uniform mat4 view; uniform mat4 projection;
out vec3 view_normal; out vec3 view_position; out vec2 texture_uv; out vec3 surface_color;
void main() {
    vec4 place = view * model * vec4(position, 1.0);
    view_position = place.xyz;
    view_normal = mat3(view) * mat3(model) * normal;
    texture_uv = uv;
    surface_color = point_color;
    gl_Position = projection * place;
}";

const FRAGMENT: &str = "
precision highp float;
in vec3 view_normal; in vec3 view_position; in vec2 texture_uv; in vec3 surface_color;
uniform vec4 color; uniform sampler2D image; uniform int mode; uniform float cutoff;
out vec4 result;
void main() {
    if (mode == 2) { result = color; return; }
    vec4 surface = color;
    if (mode == 1) { surface *= texture(image, texture_uv); }
    if (mode == 3) { surface.rgb *= surface_color; }
    if (surface.a < cutoff) { discard; }
    vec3 normal = normalize(length(view_normal) > 0.0 ? view_normal : vec3(0.0, 0.0, -1.0));
    // Both sides of the triangles are lit.
    if (dot(normal, view_position) > 0.0) { normal = -normal; }
    float key = max(dot(normal, normalize(vec3(-0.4, 0.7, -0.8))), 0.0);
    float fill = max(dot(normal, normalize(vec3(0.7, -0.1, -0.5))), 0.0);
    result = vec4(min(surface.rgb * (0.42 + 0.55 * key + 0.15 * fill), vec3(1.0)) * surface.a, surface.a);
}";

impl Renderer {
    /// # Safety
    /// The context must be current.
    unsafe fn paint(&mut self, gl: &Arc<glow::Context>, view: Mat4, projection: Mat4, options: Options, line_color: [f32; 4]) {
        unsafe {
            if let Some((model, images)) = self.source.take() {
                self.objects = Objects::create(gl, model, &images, self.bounds).inspect_err(|e| eprintln!("{e}")).ok();
            }
            let Some(objects) = &self.objects else { return };
            gl.depth_mask(true);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LEQUAL);
            gl.disable(glow::CULL_FACE);
            objects.paint(view, projection, options, line_color);
            gl.polygon_mode(glow::FRONT_AND_BACK, glow::FILL);
            gl.disable(glow::DEPTH_TEST);
            gl.depth_mask(true);
            gl.bind_vertex_array(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.use_program(None);
        }
    }
}

impl Objects {
    unsafe fn create(gl: &Arc<glow::Context>, model: Model, images: &ModelImages, bounds: (Vec3, Vec3)) -> Result<Self, String> {
        unsafe {
            let program = create_program(gl)?;
            let mut meshes = Vec::new();
            for mesh in &model.meshes {
                let colors = mesh.colors.iter().copied().chain(std::iter::repeat(Vec3::ONE));
                let vertices: Vec<f32> = mesh
                    .positions
                    .iter()
                    .zip(&mesh.normals)
                    .zip(&mesh.uvs)
                    .zip(colors)
                    .flat_map(|(((p, n), uv), c)| [p.x, p.y, p.z, n.x, n.y, n.z, uv.x, uv.y, c.x, c.y, c.z])
                    .collect();
                let array = gl.create_vertex_array()?;
                let buffers = [gl.create_buffer()?, gl.create_buffer()?];
                gl.bind_vertex_array(Some(array));
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffers[0]));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&vertices), glow::STATIC_DRAW);
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(buffers[1]));
                gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, bytes(&mesh.indices), glow::STATIC_DRAW);
                for (location, size, offset) in [(0, 3, 0), (1, 3, 12), (2, 2, 24), (3, 3, 32)] {
                    gl.enable_vertex_attrib_array(location);
                    gl.vertex_attrib_pointer_f32(location, size, glow::FLOAT, false, 44, offset);
                }
                meshes.push((array, buffers, mesh.parts.clone()));
            }
            let mut textures = HashMap::new();
            let limit = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE).max(1) as usize;
            for (&key, image) in images.iter().filter(|(_, i)| i.width > 0 && i.height > 0 && i.width.max(i.height) <= limit) {
                let texture = gl.create_texture()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                let data = glow::PixelUnpackData::Slice(Some(&image.pixels));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                let (width, height) = (image.width as i32, image.height as i32);
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, width, height, 0, glow::RGBA, glow::UNSIGNED_BYTE, data);
                gl.generate_mipmap(glow::TEXTURE_2D);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                textures.insert(key, texture);
            }
            let lines = grid_lines(bounds);
            let array = gl.create_vertex_array()?;
            let buffer = gl.create_buffer()?;
            gl.bind_vertex_array(Some(array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes(&lines), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            Ok(Self { gl: gl.clone(), program, meshes, draws: model.draws, textures, grid: (array, buffer, lines.len() as i32 / 3) })
        }
    }

    unsafe fn paint(&self, view: Mat4, projection: Mat4, options: Options, line_color: [f32; 4]) {
        unsafe {
            let gl = &self.gl;
            gl.use_program(Some(self.program));
            let location = |name: &str| gl.get_uniform_location(self.program, name);
            let matrix = |name: &str, value: &Mat4| gl.uniform_matrix_4_f32_slice(location(name).as_ref(), false, &value.to_cols_array());
            matrix("view", &view);
            matrix("projection", &projection);
            gl.active_texture(glow::TEXTURE0);
            gl.uniform_1_i32(location("image").as_ref(), 0);
            let (color, mode, cutoff) = (location("color"), location("mode"), location("cutoff"));
            if options.has_grid {
                matrix("model", &Mat4::IDENTITY);
                gl.uniform_1_i32(mode.as_ref(), 2);
                let alpha = 0.35;
                let [r, g, b, _] = line_color.map(|c| c * alpha);
                gl.uniform_4_f32(color.as_ref(), r, g, b, alpha);
                gl.bind_vertex_array(Some(self.grid.0));
                gl.draw_arrays(glow::LINES, 0, self.grid.2);
            }
            if options.is_wireframe {
                gl.polygon_mode(glow::FRONT_AND_BACK, glow::LINE);
            }
            // Transparent images come last, and do not hide what is behind them.
            for wants_transparent in [false, true] {
                gl.depth_mask(!wants_transparent);
                for draw in &self.draws {
                    let texture = draw.surface.image.filter(|_| options.has_textures).and_then(|image| self.textures.get(&image));
                    let is_transparent = draw.surface.is_transparent && options.has_textures;
                    if is_transparent != wants_transparent {
                        continue;
                    }
                    let (array, _, parts) = &self.meshes[draw.mesh];
                    let part = &parts[draw.part];
                    matrix("model", &draw.matrix);
                    // The colors of the points are often used for other things, but not if there is no image.
                    let shown = if texture.is_some() { 1 } else { 3 * i32::from(options.has_textures && draw.surface.image.is_none()) };
                    gl.uniform_1_i32(mode.as_ref(), shown);
                    gl.uniform_1_f32(cutoff.as_ref(), if is_transparent { 0.004 } else { 0.0 });
                    let [r, g, b, a] = if options.has_textures { draw.surface.color } else { [0.75, 0.78, 0.82, 1.0] };
                    gl.uniform_4_f32(color.as_ref(), r, g, b, if is_transparent { a } else { 1.0 });
                    gl.blend_func(glow::ONE, if is_transparent { glow::ONE_MINUS_SRC_ALPHA } else { glow::ZERO });
                    gl.bind_texture(glow::TEXTURE_2D, texture.copied());
                    gl.bind_vertex_array(Some(*array));
                    gl.draw_elements(glow::TRIANGLES, part.len() as i32, glow::UNSIGNED_INT, part.start as i32 * 4);
                }
            }
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
        }
    }
}

impl Drop for Objects {
    fn drop(&mut self) {
        // SAFETY: Views are dropped in the thread of the window, whose context stays current.
        unsafe {
            let gl = &self.gl;
            gl.delete_program(self.program);
            for (array, buffers, _) in &self.meshes {
                gl.delete_vertex_array(*array);
                buffers.iter().for_each(|&b| gl.delete_buffer(b));
            }
            self.textures.values().for_each(|&t| gl.delete_texture(t));
            gl.delete_vertex_array(self.grid.0);
            gl.delete_buffer(self.grid.1);
        }
    }
}

unsafe fn create_program(gl: &glow::Context) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        let is_embedded = gl.version().is_embedded;
        let version = if is_embedded { "#version 300 es" } else { "#version 140" };
        let mut shaders = Vec::new();
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{version}\n{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        for (location, name) in ["position", "normal", "uv", "point_color"].into_iter().enumerate() {
            gl.bind_attrib_location(program, location as u32, name);
        }
        gl.link_program(program);
        shaders.into_iter().for_each(|s| gl.delete_shader(s));
        if gl.get_program_link_status(program) { Ok(program) } else { Err(gl.get_program_info_log(program)) }
    }
}

/// Lines on the ground below the model, with a round distance.
fn grid_lines((min, max): (Vec3, Vec3)) -> Vec<f32> {
    let size = (max - min).max_element().max(1e-3);
    let step = 10f32.powf((size / 4.0).log10().floor());
    let count = ((size / step).ceil() as i32).clamp(4, 40);
    let center = ((min + max) / 2.0 / step).round() * step;
    let half = count as f32 * step;
    (-count..=count)
        .flat_map(|i| {
            let offset = i as f32 * step;
            let y = min.y;
            [
                [center.x + offset, y, center.z - half, center.x + offset, y, center.z + half],
                [center.x - half, y, center.z + offset, center.x + half, y, center.z + offset],
            ]
        })
        .flatten()
        .collect()
}

fn bytes<T: Copy>(values: &[T]) -> &[u8] {
    // SAFETY: The function is only used for numbers, whose bytes all have values.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast(), size_of_val(values)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_follows_the_pointer() {
        for (yaw, pitch) in [(0.0, 0.0), (0.6, 0.35), (2.5, -0.7), (-1.8, 1.1)] {
            let camera = || Camera { yaw, pitch, ..Camera::around(Vec3::splat(-1.0), Vec3::ONE) };
            let front = camera().direction();
            // The place in a window with 100 x 100 points, whose y axis goes down.
            let place = |camera: &Camera, point: Vec3| {
                let point = (camera.projection(1.0) * camera.view()).project_point3(point);
                Vec2::new(point.x, -point.y) * 50.0
            };
            for drag in [Vec2::new(10.0, 0.0), Vec2::new(-10.0, 0.0), Vec2::new(0.0, 10.0), Vec2::new(0.0, -10.0)] {
                let mut turned = camera();
                turned.turn(drag);
                let way = place(&turned, front) - place(&camera(), front);
                assert!(way.dot(drag) > 0.0, "turned by {drag:?} at {yaw} {pitch}: {way:?}");
                let mut shifted = camera();
                shifted.shift(drag, 100.0);
                let way = place(&shifted, Vec3::ZERO) - place(&camera(), Vec3::ZERO);
                assert!((way - drag).length() < 0.2, "moved by {drag:?} at {yaw} {pitch}: {way:?}");
            }
        }
    }

    #[test]
    fn the_whole_model_is_in_view() {
        let (min, max) = (Vec3::new(-1.0, 0.0, 2.0), Vec3::new(3.0, 5.0, 6.0));
        let camera = Camera::around(min, max);
        let matrix = camera.projection(1.0) * camera.view();
        for corner in [min, max, Vec3::new(min.x, max.y, min.z), Vec3::new(max.x, min.y, max.z)] {
            let point = matrix.project_point3(corner);
            assert!(point.x.abs() < 1.0 && point.y.abs() < 1.0 && point.z.abs() < 1.0, "{point}");
        }
    }

    #[test]
    fn flat_models_are_seen_from_the_front() {
        let camera = Camera::around(Vec3::new(-1.0, -1.0, 0.0), Vec3::new(1.0, 1.0, 0.0));
        let matrix = camera.projection(1.0) * camera.view();
        // The right side of a sprite is on the right side of the view.
        assert!(matrix.project_point3(Vec3::X).x > 0.0);
        assert!(matrix.project_point3(Vec3::Y).y > 0.0);
    }
}
