//! The numbers which Unity uses for its classes.

pub const GAME_OBJECT: i32 = 1;
pub const COMPONENT: i32 = 2;
pub const TRANSFORM: i32 = 4;
pub const MATERIAL: i32 = 21;
pub const MESH_RENDERER: i32 = 23;
pub const TEXTURE_2D: i32 = 28;
pub const GRAPHICS_SETTINGS: i32 = 30;
pub const MESH_FILTER: i32 = 33;
pub const OCCLUSION_CULLING_SETTINGS: i32 = 29;
pub const MESH: i32 = 43;
pub const SHADER: i32 = 48;
pub const TEXT_ASSET: i32 = 49;
pub const COMPUTE_SHADER: i32 = 72;
pub const ANIMATION_CLIP: i32 = 74;
pub const AUDIO_CLIP: i32 = 83;
pub const RENDER_TEXTURE: i32 = 84;
pub const CUBEMAP: i32 = 89;
pub const AVATAR: i32 = 90;
pub const ANIMATOR: i32 = 95;
pub const ANIMATION: i32 = 111;
pub const ANIMATOR_CONTROLLER: i32 = 91;
pub const SHADER_NAME_REGISTRY: i32 = 94;
pub const RENDER_SETTINGS: i32 = 104;
pub const MONO_BEHAVIOUR: i32 = 114;
pub const MONO_SCRIPT: i32 = 115;
pub const MONO_MANAGER: i32 = 116;
pub const TEXTURE_3D: i32 = 117;
pub const FONT: i32 = 128;
pub const PLAYER_SETTINGS: i32 = 129;
pub const PHYSICS_MATERIAL: i32 = 134;
pub const SKINNED_MESH_RENDERER: i32 = 137;
pub const BUILD_SETTINGS: i32 = 141;
pub const ASSET_BUNDLE: i32 = 142;
pub const ASSET_BUNDLE_MANIFEST: i32 = 290;
pub const RESOURCE_MANAGER: i32 = 147;
pub const PRELOAD_DATA: i32 = 150;
pub const MOVIE_TEXTURE: i32 = 152;
pub const TERRAIN_DATA: i32 = 156;
pub const LIGHTMAP_SETTINGS: i32 = 157;
pub const WEB_CAM_TEXTURE: i32 = 158;
pub const TEXTURE_2D_ARRAY: i32 = 187;
pub const CUBEMAP_ARRAY: i32 = 188;
pub const NAV_MESH_SETTINGS: i32 = 196;
pub const SHADER_VARIANT_COLLECTION: i32 = 200;
pub const LOD_GROUP: i32 = 205;
pub const SPRITE_RENDERER: i32 = 212;
pub const SPRITE: i32 = 213;
pub const CANVAS_RENDERER: i32 = 222;
pub const CANVAS: i32 = 223;
pub const RECT_TRANSFORM: i32 = 224;
pub const CANVAS_GROUP: i32 = 225;
pub const ANIMATOR_OVERRIDE_CONTROLLER: i32 = 221;
pub const PHYSICS_MATERIAL_2D: i32 = 62;
pub const LIGHTMAP_PARAMETERS: i32 = 1113;
pub const VIDEO_CLIP: i32 = 329;
pub const VIDEO_CLIP_OLD: i32 = 327;
pub const AVATAR_MASK: i32 = 319;
pub const SPRITE_ATLAS: i32 = 687078895;
pub const TERRAIN_LAYER: i32 = 1953259897;
pub const LIGHTING_SETTINGS: i32 = 850595691;
pub const AUDIO_MIXER_CONTROLLER: i32 = 241;
pub const FLARE: i32 = 121;

/// Settings of the whole game with the names of their files in the project.
pub const MANAGERS: &[(i32, &str)] = &[
    (5, "TimeManager"),
    (11, "AudioManager"),
    (13, "InputManager"),
    (19, "Physics2DSettings"),
    (30, "GraphicsSettings"),
    (47, "QualitySettings"),
    (55, "DynamicsManager"),
    (78, "TagManager"),
    (98, "DelayedCallManager"),
    (126, "NavMeshAreas"),
    (129, "ProjectSettings"),
    (149, "NetworkManager"),
    (236, "ClusterInputManager"),
    (300, "RuntimeInitializeOnLoadManager"),
    (310, "UnityConnectSettings"),
    (655991488, "MultiplayerManager"),
    (937362698, "VFXManager"),
    (1403656975, "StreamingManager"),
];

/// Objects which only exist in the files of a game, or which other files of the project replace.
pub fn is_internal(class_id: i32) -> bool {
    matches!(
        class_id,
        BUILD_SETTINGS | ASSET_BUNDLE | ASSET_BUNDLE_MANIFEST | RESOURCE_MANAGER | PRELOAD_DATA | MONO_MANAGER | SHADER_NAME_REGISTRY
    )
}

/// Whether objects of a class can only be a part of a scene.
pub fn is_scene_settings(class_id: i32) -> bool {
    matches!(class_id, OCCLUSION_CULLING_SETTINGS | RENDER_SETTINGS | LIGHTMAP_SETTINGS | NAV_MESH_SETTINGS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ripper_io::UnityVersion;
    use ripper_io::tpk::TypeDatabase;

    #[test]
    fn numbers_belong_to_the_right_classes() {
        let name = |class_id| TypeDatabase::get().class(class_id, UnityVersion::new(2022, 3, 0)).map(|class| class.name.to_string());
        assert_eq!(name(ASSET_BUNDLE_MANIFEST).as_deref(), Some("AssetBundleManifest"));
        assert_eq!(name(236).as_deref(), Some("ClusterInputManager"));
    }
}
