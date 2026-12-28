//! Puts the meshes of a prefab or a scene together, so that they can be shown.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use glam::{Mat4, Quat, Vec2, Vec3};
use rayon::prelude::*;
use ripper_io::{Pointer, Result, Value, bail};

use crate::class;
use crate::game::{AssetId, Game};
use crate::mesh::{Mesh, Topology, read_mesh};

/// Meshes and the places where they are drawn.
#[derive(Default)]
pub struct Model {
    pub meshes: Vec<ModelMesh>,
    pub draws: Vec<Draw>,
}

/// Points and triangles in the form in which graphics cards need them.
pub struct ModelMesh {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub uvs: Vec<Vec2>,
    /// The colors of the points, or nothing if there are none
    pub colors: Vec<Vec3>,
    pub indices: Vec<u32>,
    /// The range of indices of every part. Each one has its own material.
    pub parts: Vec<std::ops::Range<u32>>,
}

/// One part of a mesh with its material.
pub struct Draw {
    pub mesh: usize,
    pub part: usize,
    pub matrix: Mat4,
    pub surface: Surface,
}

/// How a part of a mesh is drawn: the image and the color of its material.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    pub image: Option<SurfaceImage>,
    pub color: [f32; 4],
    /// Things behind it can be seen.
    pub is_transparent: bool,
}

impl Default for Surface {
    fn default() -> Self {
        Self { image: None, color: [1.0; 4], is_transparent: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceImage {
    Texture(AssetId),
    Sprite(AssetId),
}

/// Larger scenes would need too much memory.
const MAX_INDICES: usize = 60_000_000;

impl ModelMesh {
    pub fn new(mesh: &Mesh) -> Self {
        let has_normals = mesh.normals.len() == mesh.positions.len();
        let mut result = Self {
            positions: mesh.positions.clone(),
            normals: if has_normals { mesh.normals.clone() } else { mesh.computed_normals() },
            // Images start at the top, but texture coordinates at the bottom.
            uvs: mesh.uvs[0].iter().map(|uv| Vec2::new(uv.x, 1.0 - uv.y)).collect(),
            colors: Vec::new(),
            indices: Vec::new(),
            parts: Vec::new(),
        };
        result.uvs.resize(result.positions.len(), Vec2::ZERO);
        // Some meshes only have the color black, because their shaders use the other part of it.
        if mesh.colors.len() == mesh.positions.len() && mesh.colors.iter().any(|color| color.truncate() != Vec3::ZERO) {
            result.colors = mesh.colors.iter().map(|color| color.truncate()).collect();
        }
        for part in &mesh.parts {
            let start = result.indices.len() as u32;
            if part.topology == Topology::Triangles {
                let is_valid = |triangle: &&[u32; 3]| triangle.iter().all(|&i| (i as usize) < mesh.positions.len());
                result.indices.extend(part.indices.as_chunks::<3>().0.iter().filter(is_valid).flatten());
            }
            result.parts.push(start..result.indices.len() as u32);
        }
        result
    }

    /// A rectangle for a sprite.
    fn quad(min: Vec2, max: Vec2) -> Self {
        let corners = [(min.x, min.y, 0.0, 1.0), (max.x, min.y, 1.0, 1.0), (max.x, max.y, 1.0, 0.0), (min.x, max.y, 0.0, 0.0)];
        Self {
            positions: corners.map(|(x, y, ..)| Vec3::new(x, y, 0.0)).to_vec(),
            normals: vec![Vec3::NEG_Z; 4],
            uvs: corners.map(|(.., u, v)| Vec2::new(u, v)).to_vec(),
            colors: Vec::new(),
            indices: vec![0, 1, 2, 0, 2, 3],
            parts: vec![0..6],
        }
    }
}

impl Model {
    pub fn from_mesh(game: &Game, id: AssetId) -> Result<Model> {
        let mesh = ModelMesh::new(&read_mesh(game, id)?);
        let draws = (0..mesh.parts.len()).map(|part| Draw { mesh: 0, part, matrix: Mat4::IDENTITY, surface: Surface::default() }).collect();
        Ok(Model { meshes: vec![mesh], draws })
    }

    /// A ball with a material.
    pub fn ball(game: &Game, material: AssetId) -> Model {
        let (rows, columns) = (32u32, 64u32);
        let mut mesh = ModelMesh {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
            parts: Vec::new(),
        };
        for row in 0..=rows {
            for column in 0..=columns {
                let (u, v) = (column as f32 / columns as f32, row as f32 / rows as f32);
                let (sin_pitch, cos_pitch) = ((v - 0.5) * std::f32::consts::PI).sin_cos();
                let (sin_yaw, cos_yaw) = (u * std::f32::consts::TAU).sin_cos();
                let direction = Vec3::new(cos_yaw * cos_pitch, -sin_pitch, sin_yaw * cos_pitch);
                mesh.positions.push(direction);
                mesh.normals.push(direction);
                mesh.uvs.push(Vec2::new(u * 2.0, v));
            }
        }
        for row in 0..rows {
            for column in 0..columns {
                let first = row * (columns + 1) + column;
                let below = first + columns + 1;
                mesh.indices.extend([first, below, first + 1, first + 1, below, below + 1]);
            }
        }
        mesh.parts.push(0..mesh.indices.len() as u32);
        let draw = Draw { mesh: 0, part: 0, matrix: Mat4::IDENTITY, surface: read_surface(game, material) };
        Model { meshes: vec![mesh], draws: vec![draw] }
    }

    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }

    pub fn triangle_count(&self) -> usize {
        self.draws.iter().map(|d| self.meshes[d.mesh].parts[d.part].len() / 3).sum()
    }

    /// The smallest box around everything.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let mut boxes: HashMap<usize, (Vec3, Vec3)> = HashMap::new();
        let mut result = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for draw in &self.draws {
            let (min, max) = *boxes.entry(draw.mesh).or_insert_with(|| {
                let points = self.meshes[draw.mesh].positions.iter().filter(|p| p.is_finite());
                points.fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(min, max), &p| (min.min(p), max.max(p)))
            });
            if min.x > max.x {
                continue;
            }
            for corner in 0..8 {
                let pick = |axis: usize| if corner >> axis & 1 == 0 { min[axis] } else { max[axis] };
                let point = draw.matrix.transform_point3(Vec3::new(pick(0), pick(1), pick(2)));
                result = (result.0.min(point), result.1.max(point));
            }
        }
        if result.0.x > result.1.x { (Vec3::ZERO, Vec3::ZERO) } else { result }
    }

    /// All images of the materials.
    pub fn images(&self) -> HashSet<SurfaceImage> {
        self.draws.iter().filter_map(|d| d.surface.image).collect()
    }

    /// Whether some objects have parts which can be put together
    pub fn has_parts(game: &Game, objects: &[AssetId]) -> bool {
        const PARTS: [i32; 3] = [class::MESH_RENDERER, class::SKINNED_MESH_RENDERER, class::SPRITE_RENDERER];
        objects.iter().any(|&id| PARTS.contains(&game.class_id(id)))
    }

    /// Puts the visible parts of some objects together.
    pub fn from_objects(game: &Game, objects: &[AssetId]) -> Result<Model> {
        Builder::new(game, objects).build()
    }
}

/// An object in the hierarchy.
#[derive(Default)]
struct Place {
    parent: Option<AssetId>,
    matrix: Mat4,
    game_object: Option<AssetId>,
}

struct Builder<'a> {
    game: &'a Game,
    /// The parts which can be seen, with their values.
    renderers: Vec<(AssetId, Value)>,
    /// The meshes of the objects.
    filters: HashMap<AssetId, Option<AssetId>>,
    places: HashMap<AssetId, Place>,
    transforms: HashMap<AssetId, AssetId>,
    active: HashMap<AssetId, bool>,
    /// Simple versions of objects, which are only shown from far away.
    distant: HashSet<AssetId>,
    model: Model,
    known: HashMap<AssetId, Option<usize>>,
    surfaces: HashMap<AssetId, Surface>,
}

impl<'a> Builder<'a> {
    fn new(game: &'a Game, objects: &[AssetId]) -> Self {
        let mut result = Builder {
            game,
            renderers: Vec::new(),
            filters: HashMap::new(),
            places: HashMap::new(),
            transforms: HashMap::new(),
            active: HashMap::new(),
            distant: HashSet::new(),
            model: Model::default(),
            known: HashMap::new(),
            surfaces: HashMap::new(),
        };
        const WANTED: [i32; 8] = [
            class::GAME_OBJECT,
            class::TRANSFORM,
            class::RECT_TRANSFORM,
            class::MESH_FILTER,
            class::MESH_RENDERER,
            class::SKINNED_MESH_RENDERER,
            class::SPRITE_RENDERER,
            class::LOD_GROUP,
        ];
        let values: Vec<(AssetId, i32, Value)> = objects
            .par_iter()
            .map(|&id| (id, game.class_id(id)))
            .filter(|(_, class_id)| WANTED.contains(class_id))
            .filter_map(|(id, class_id)| Some((id, class_id, game.read(id).ok()?)))
            .collect();
        for (id, class_id, value) in values {
            let resolve = |name: &str| game.resolve(id.file, value.pointer(name));
            match class_id {
                class::GAME_OBJECT => {
                    result.active.insert(id, value.int("m_IsActive") != 0);
                }
                class::TRANSFORM | class::RECT_TRANSFORM => {
                    let game_object = resolve("m_GameObject");
                    if let Some(object) = game_object {
                        result.transforms.insert(object, id);
                    }
                    let place = Place { parent: resolve("m_Father"), matrix: local_matrix(&value), game_object };
                    result.places.insert(id, place);
                }
                class::MESH_FILTER => {
                    if let Some(object) = resolve("m_GameObject") {
                        result.filters.insert(object, resolve("m_Mesh"));
                    }
                }
                class::LOD_GROUP => {
                    for level in value.at("m_LODs").items().iter().skip(1) {
                        let renderers = level.at("renderers").items().iter();
                        result.distant.extend(renderers.filter_map(|r| game.resolve(id.file, r.pointer("renderer"))));
                    }
                }
                _ => result.renderers.push((id, value)),
            }
        }
        result
    }

    fn world(&self, transform: AssetId) -> Mat4 {
        let mut result = Mat4::IDENTITY;
        let mut next = Some(transform);
        // Broken files could have circles.
        for _ in 0..1000 {
            let Some(place) = next.and_then(|id| self.places.get(&id)) else { break };
            result = place.matrix * result;
            next = place.parent;
        }
        result
    }

    fn is_active(&self, object: AssetId) -> bool {
        let mut next = self.transforms.get(&object).copied();
        if next.is_none() {
            return self.active.get(&object).copied().unwrap_or(true);
        }
        for _ in 0..1000 {
            let Some(place) = next.and_then(|id| self.places.get(&id)) else { break };
            if place.game_object.is_some_and(|object| self.active.get(&object) == Some(&false)) {
                return false;
            }
            next = place.parent;
        }
        true
    }

    fn build(mut self) -> Result<Model> {
        let renderers = std::mem::take(&mut self.renderers);
        let is_shown = |id: AssetId, value: &Value| {
            let object = self.game.resolve(id.file, value.pointer("m_GameObject"));
            value.int("m_Enabled") != 0 && !self.distant.contains(&id) && object.is_none_or(|object| self.is_active(object))
        };
        let shown: Vec<_> = renderers.iter().filter(|(id, value)| is_shown(*id, value)).collect();
        // Many prefabs are hidden until the game uses them.
        let shown = if shown.is_empty() { renderers.iter().collect() } else { shown };
        for (id, value) in shown {
            if self.model.meshes.iter().map(|m| m.indices.len()).sum::<usize>() > MAX_INDICES {
                break;
            }
            self.add_renderer(*id, value);
        }
        if self.model.is_empty() {
            bail!("there is nothing to show");
        }
        Ok(self.model)
    }

    fn add_renderer(&mut self, id: AssetId, value: &Value) -> Option<()> {
        let game = self.game;
        let class_id = game.class_id(id);
        let object = game.resolve(id.file, value.pointer("m_GameObject"));
        let transform = object.and_then(|object| self.transforms.get(&object)).copied();
        let mut matrix = transform.map_or(Mat4::IDENTITY, |t| self.world(t));
        if class_id == class::SPRITE_RENDERER {
            return self.add_sprite(id, value, matrix);
        }
        let (mesh, parts) = if class_id == class::SKINNED_MESH_RENDERER {
            let mesh = read_mesh(game, game.resolve(id.file, value.pointer("m_Mesh"))?).ok()?;
            let mut result = ModelMesh::new(&mesh);
            if self.apply_bones(id, value, &mesh, &mut result) {
                matrix = Mat4::IDENTITY;
            }
            let count = result.parts.len();
            self.model.meshes.push(result);
            (self.model.meshes.len() - 1, 0..count)
        } else {
            let mesh = self.mesh((*self.filters.get(&object?)?)?)?;
            let count = self.model.meshes[mesh].parts.len();
            let (first, used) =
                (value.int("m_StaticBatchInfo.firstSubMesh") as usize, value.int("m_StaticBatchInfo.subMeshCount") as usize);
            if used > 0 {
                // Unity has moved the points of static objects already.
                let root = game.resolve(id.file, value.pointer("m_StaticBatchRoot"));
                matrix = root.map_or(Mat4::IDENTITY, |root| self.world(root));
                (mesh, first.min(count)..(first + used).min(count))
            } else {
                (mesh, 0..count)
            }
        };
        let materials: Vec<Option<AssetId>> =
            value.at("m_Materials").items().iter().map(|m| m.as_pointer().and_then(|p| game.resolve(id.file, p))).collect();
        for (index, part) in parts.enumerate() {
            let material = materials.get(index).or(materials.last()).copied().flatten();
            let surface = material.map_or_else(Surface::default, |m| self.surface(m));
            self.model.draws.push(Draw { mesh, part, matrix, surface });
        }
        Some(())
    }

    fn mesh(&mut self, id: AssetId) -> Option<usize> {
        if let Some(&known) = self.known.get(&id) {
            return known;
        }
        let result = read_mesh(self.game, id).ok().map(|mesh| {
            self.model.meshes.push(ModelMesh::new(&mesh));
            self.model.meshes.len() - 1
        });
        self.known.insert(id, result);
        result
    }

    /// Moves the points to the places where the bones are.
    fn apply_bones(&self, id: AssetId, value: &Value, mesh: &Mesh, result: &mut ModelMesh) -> bool {
        let bones: Vec<Option<AssetId>> =
            value.at("m_Bones").items().iter().map(|b| b.as_pointer().and_then(|p| self.game.resolve(id.file, p))).collect();
        if bones.is_empty() || mesh.weights.len() != mesh.positions.len() || mesh.bind_poses.len() < bones.len() {
            return false;
        }
        let matrices: Vec<Mat4> = bones
            .iter()
            .zip(&mesh.bind_poses)
            // The matrices in files have the rows first.
            .map(|(bone, pose)| bone.map_or(Mat4::IDENTITY, |bone| self.world(bone)) * Mat4::from_cols_array(pose).transpose())
            .collect();
        for (index, (bones, weights)) in mesh.weights.iter().enumerate() {
            let mut matrix = Mat4::ZERO;
            for (&bone, &weight) in bones.iter().zip(weights) {
                if let Some(bone) = matrices.get(usize::from(bone)).filter(|_| weight > 0.0) {
                    matrix += *bone * weight;
                }
            }
            if matrix != Mat4::ZERO {
                result.positions[index] = matrix.transform_point3(result.positions[index]);
                result.normals[index] = matrix.transform_vector3(result.normals[index]).normalize_or_zero();
            }
        }
        true
    }

    fn add_sprite(&mut self, id: AssetId, value: &Value, matrix: Mat4) -> Option<()> {
        let sprite_id = self.game.resolve(id.file, value.pointer("m_Sprite"))?;
        let sprite = self.game.read(sprite_id).ok()?;
        let units = sprite.float("m_PixelsToUnits").max(0.001);
        let mut size = Vec2::new(sprite.float("m_Rect.width"), sprite.float("m_Rect.height")) / units;
        if value.int("m_DrawMode") != 0 {
            size = Vec2::new(value.float("m_Size.x"), value.float("m_Size.y"));
        }
        let pivot = if sprite.get("m_Pivot").is_some() {
            Vec2::new(sprite.float("m_Pivot.x"), sprite.float("m_Pivot.y"))
        } else {
            Vec2::splat(0.5)
        };
        let flip = Vec3::new(if value.int("m_FlipX") != 0 { -1.0 } else { 1.0 }, if value.int("m_FlipY") != 0 { -1.0 } else { 1.0 }, 1.0);
        self.model.meshes.push(ModelMesh::quad(-pivot * size, (Vec2::ONE - pivot) * size));
        let color = ["r", "g", "b", "a"].map(|name| value.float(&format!("m_Color.{name}")));
        let surface = Surface { image: Some(SurfaceImage::Sprite(sprite_id)), color, is_transparent: true };
        self.model.draws.push(Draw { mesh: self.model.meshes.len() - 1, part: 0, matrix: matrix * Mat4::from_scale(flip), surface });
        Some(())
    }

    fn surface(&mut self, material: AssetId) -> Surface {
        *self.surfaces.entry(material).or_insert_with(|| read_surface(self.game, material))
    }
}

fn local_matrix(value: &Value) -> Mat4 {
    let vector =
        |name: &str| Vec3::new(value.float(&format!("{name}.x")), value.float(&format!("{name}.y")), value.float(&format!("{name}.z")));
    let rotation = value.at("m_LocalRotation");
    let rotation = Quat::from_xyzw(rotation.float("x"), rotation.float("y"), rotation.float("z"), rotation.float("w"));
    let rotation = if rotation.length_squared() > 0.0 { rotation.normalize() } else { Quat::IDENTITY };
    Mat4::from_scale_rotation_translation(vector("m_LocalScale"), rotation, vector("m_LocalPosition"))
}

/// The main texture and color of a material.
pub fn read_surface(game: &Game, material: AssetId) -> Surface {
    let mut result = Surface::default();
    let Ok(value) = game.read(material) else { return result };
    let name = |key: &Value| key.as_str().map_or_else(|| key.str("name").to_owned(), str::to_owned);
    let textures: Vec<(String, Pointer)> =
        value.at("m_SavedProperties.m_TexEnvs").entries().iter().map(|(key, value)| (name(key), value.pointer("m_Texture"))).collect();
    let is_color = |name: &str| {
        !["bump", "normal", "mask", "metal", "occlusion", "spec", "lut", "noise"].iter().any(|n| name.to_lowercase().contains(n))
    };
    let named = ["_BaseMap", "_MainTex", "_BaseColorMap", "_Albedo", "_MainTexture"];
    let named = named.iter().filter_map(|name| textures.iter().find(|(n, p)| n == name && !p.is_null())).next();
    let texture = named.or_else(|| textures.iter().find(|(name, pointer)| !pointer.is_null() && is_color(name)));
    result.image = texture
        .and_then(|&(_, pointer)| game.resolve(material.file, pointer))
        .filter(|&id| game.class_id(id) == class::TEXTURE_2D)
        .map(SurfaceImage::Texture);
    let colors = value.at("m_SavedProperties.m_Colors").entries();
    let color = ["_BaseColor", "_Color", "_MainColor"].iter().find_map(|wanted| colors.iter().find(|(key, _)| name(key) == *wanted));
    if let Some((_, color)) = color {
        result.color = ["r", "g", "b", "a"].map(|name| color.float(name));
    }
    result.is_transparent = is_transparent(game, material, &value);
    if !result.is_transparent {
        // Materials for solid objects often have a color without any opacity.
        result.color[3] = 1.0;
    }
    result
}

/// Transparent materials are drawn after others. The shader decides about it if the material does not.
fn is_transparent(game: &Game, material: AssetId, value: &Value) -> bool {
    const FIRST_QUEUE: i64 = 2501;
    let floats = value.at("m_SavedProperties.m_Floats").entries();
    let factor = floats.iter().find(|(key, _)| key.as_str().unwrap_or_else(|| key.str("name")) == "_DstBlend");
    if let Some((_, factor)) = factor {
        return factor.as_f32().is_some_and(|f| f > 0.0);
    }
    let queue = value.int("m_CustomRenderQueue");
    if queue > 0 {
        return queue >= FIRST_QUEUE;
    }
    let tags = |tags: &Value, name: &str| {
        let entry = tags.entries().iter().find(|(key, _)| key.as_str().is_some_and(|k| k.eq_ignore_ascii_case(name)));
        entry.and_then(|(_, value)| value.as_str()).map(str::to_lowercase)
    };
    let shader = game.resolve(material.file, value.pointer("m_Shader")).and_then(|shader| game.read_start(shader, "m_ParsedForm").ok());
    let queue = shader.as_ref().and_then(|shader| tags(shader.at("m_ParsedForm.m_SubShaders").items().first()?.at("m_Tags.tags"), "Queue"));
    queue.is_some_and(|queue| queue.starts_with("transparent") || queue.starts_with("overlay"))
}

/// An image for each of the images of a model.
pub type ModelImages = HashMap<SurfaceImage, Arc<crate::texture::Image>>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::MeshPart;

    #[test]
    fn triangles_with_missing_points_are_left_out() {
        let part = |topology, indices: &[u32]| MeshPart { topology, indices: indices.to_vec() };
        let parts =
            vec![part(Topology::Triangles, &[0, 1, 9, 0, 1, 2]), part(Topology::Lines, &[0, 1]), part(Topology::Triangles, &[2, 1, 0, 3])];
        let mesh = ModelMesh::new(&Mesh { positions: vec![Vec3::ZERO; 4], parts, ..Mesh::default() });
        assert_eq!(mesh.indices, [0, 1, 2, 2, 1, 0]);
        assert_eq!(mesh.parts, [0..3, 3..3, 3..6]);
    }

    #[test]
    fn colors_are_used_if_they_are_visible() {
        let mesh =
            |colors: [glam::Vec4; 2]| ModelMesh::new(&Mesh { positions: vec![Vec3::ZERO; 2], colors: colors.into(), ..Mesh::default() });
        assert_eq!(mesh([glam::Vec4::W, glam::Vec4::new(1.0, 0.5, 0.0, 1.0)]).colors, [Vec3::ZERO, Vec3::new(1.0, 0.5, 0.0)]);
        assert!(mesh([glam::Vec4::W; 2]).colors.is_empty());
    }

    #[test]
    fn bounds_follow_the_places_of_the_meshes() {
        let mesh = ModelMesh::quad(Vec2::ZERO, Vec2::ONE);
        let draw = Draw { mesh: 0, part: 0, matrix: Mat4::from_translation(Vec3::X * 2.0), surface: Surface::default() };
        let model = Model { meshes: vec![mesh], draws: vec![draw] };
        assert_eq!(model.bounds(), (Vec3::new(2.0, 0.0, 0.0), Vec3::new(3.0, 1.0, 0.0)));
        assert_eq!(model.triangle_count(), 2);
    }
}
