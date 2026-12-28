//! Fills fields which only exist in projects, and creates the files which every project needs.

use std::collections::HashMap;
use std::sync::Arc;

use ripper_io::tpk::TypeDatabase;
use ripper_io::types::TypeNode;
use ripper_io::{Bytes, Pointer, UnityVersion, Value};

use crate::class;
use crate::convert::{push_default, set};
use crate::game::Game;
use crate::project::{FileKind, ProjectFile, hash};
use crate::yaml::YamlWriter;

/// The paths of the scenes by the numbers of their files.
pub fn scene_paths(game: &Game) -> HashMap<u32, String> {
    let mut result = HashMap::new();
    let numbers: HashMap<String, u32> = game.files.iter().enumerate().map(|(i, f)| (f.name.to_lowercase(), i as u32)).collect();
    for id in game.assets() {
        match game.class_id(id) {
            class::BUILD_SETTINGS => {
                let Ok(value) = game.read(id) else { continue };
                let scenes = ["scenes", "levels", "m_Scenes"]
                    .into_iter()
                    .map(|name| value.at(name).items())
                    .find(|items| !items.is_empty())
                    .unwrap_or_default();
                // Before version 5.3, the first scene was in the file `mainData`.
                let is_old = numbers.contains_key("maindata");
                for (index, path) in scenes.iter().filter_map(Value::as_str).enumerate() {
                    let name = match (is_old, index) {
                        (true, 0) => "maindata".to_owned(),
                        (true, _) => format!("level{}", index - 1),
                        _ => format!("level{index}"),
                    };
                    if let Some(&file) = numbers.get(&name) {
                        result.insert(file, path.to_owned());
                    }
                }
            }
            class::ASSET_BUNDLE => {
                let Ok(value) = game.read(id) else { continue };
                for (path, name) in value.at("m_SceneHashes").entries() {
                    if let (Some(path), Some(&file)) = (path.as_str(), name.as_str().and_then(|n| numbers.get(&n.to_lowercase()))) {
                        result.insert(file, path.to_owned());
                    }
                }
                for (path, _) in value.at("m_Container").entries() {
                    let Some(path) = path.as_str().filter(|p| p.ends_with(".unity")) else {
                        continue;
                    };
                    let name = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".unity").to_lowercase();
                    if let Some(&file) = numbers.get(&format!("buildplayer-{name}")) {
                        result.insert(file, path.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    result
}

/// Sets fields of the editor for which zero would be a bad value.
pub fn fill_defaults(class_id: i32, original: &Value, value: &mut Value, platform: u32) {
    let mut fill = |fields: &[(&str, f64)]| fields.iter().for_each(|&(field, number)| set(value, field, number));
    match class_id {
        class::GRAPHICS_SETTINGS => {
            fill(&[
                ("m_DefaultRenderingPath", 1.0),
                ("m_DefaultMobileRenderingPath", 1.0),
                ("m_FogKeepLinear", 1.0),
                ("m_FogKeepExp", 1.0),
                ("m_FogKeepExp2", 1.0),
                ("m_LightmapKeepPlain", 1.0),
                ("m_LightmapKeepDirCombined", 1.0),
                ("m_LightmapKeepDirSeparate", 1.0),
                ("m_LightmapKeepDynamic", 1.0),
                ("m_LightmapKeepDynamicPlain", 1.0),
                ("m_LightmapKeepDynamicDirCombined", 1.0),
                ("m_LightmapKeepDynamicDirSeparate", 1.0),
                ("m_LightmapKeepShadowMask", 1.0),
                ("m_LightmapKeepSubtractive", 1.0),
            ]);
            fill_tier_settings(original, value, platform);
        }
        class::LIGHTMAP_SETTINGS => fill(&[
            ("m_GIWorkflowMode", 1.0),
            ("m_LightmapEditorSettings.m_Resolution", 2.0),
            ("m_LightmapEditorSettings.m_BakeResolution", 40.0),
            ("m_LightmapEditorSettings.m_AtlasSize", 1024.0),
            ("m_LightmapEditorSettings.m_TextureWidth", 1024.0),
            ("m_LightmapEditorSettings.m_TextureHeight", 1024.0),
            ("m_LightmapEditorSettings.m_AOMaxDistance", 1.0),
            ("m_LightmapEditorSettings.m_CompAOExponent", 1.0),
            ("m_LightmapEditorSettings.m_Padding", 2.0),
            ("m_LightmapEditorSettings.m_LightmapsBakeMode", 1.0),
            ("m_LightmapEditorSettings.m_TextureCompression", 1.0),
            ("m_LightmapEditorSettings.m_ReflectionCompression", 2.0),
            ("m_LightmapEditorSettings.m_MixedBakeMode", 2.0),
            ("m_LightmapEditorSettings.m_BakeBackend", 1.0),
            ("m_LightmapEditorSettings.m_PVRDenoiserTypeDirect", 1.0),
            ("m_LightmapEditorSettings.m_PVRDenoiserTypeIndirect", 1.0),
            ("m_LightmapEditorSettings.m_PVRDenoiserTypeAO", 1.0),
            ("m_LightmapEditorSettings.m_PVREnvironmentMIS", 1.0),
            ("m_LightmapEditorSettings.m_PVRFilteringGaussRadiusDirect", 1.0),
            ("m_LightmapEditorSettings.m_PVRFilteringGaussRadiusIndirect", 5.0),
            ("m_LightmapEditorSettings.m_PVRFilteringGaussRadiusAO", 2.0),
            ("m_LightmapEditorSettings.m_PVRFilteringAtrousPositionSigmaDirect", 0.5),
            ("m_LightmapEditorSettings.m_PVRFilteringAtrousPositionSigmaIndirect", 2.0),
            ("m_LightmapEditorSettings.m_PVRFilteringAtrousPositionSigmaAO", 1.0),
            ("m_LightmapEditorSettings.m_LightProbeSampleCountMultiplier", 4.0),
            ("m_LightmapEditorSettings.m_PVRSampling", 1.0),
            ("m_LightmapEditorSettings.m_PVRDirectSampleCount", 32.0),
            ("m_LightmapEditorSettings.m_PVRSampleCount", 500.0),
            ("m_LightmapEditorSettings.m_PVRBounces", 2.0),
            ("m_LightmapEditorSettings.m_PVREnvironmentSampleCount", 256.0),
            ("m_LightmapEditorSettings.m_PVREnvironmentReferencePointCount", 2048.0),
            ("m_LightmapEditorSettings.m_PVRFilteringMode", 1.0),
            ("m_LightmapEditorSettings.m_PVRCulling", 1.0),
        ]),
        class::NAV_MESH_SETTINGS => fill(&[
            ("m_BuildSettings.agentRadius", 0.5),
            ("m_BuildSettings.agentHeight", 2.0),
            ("m_BuildSettings.agentSlope", 45.0),
            ("m_BuildSettings.agentClimb", 0.4),
            ("m_BuildSettings.minRegionArea", 2.0),
            ("m_BuildSettings.cellSize", 0.16666667),
            ("m_BuildSettings.tileSize", 256.0),
        ]),
        class::OCCLUSION_CULLING_SETTINGS => fill(&[
            ("m_OcclusionBakeSettings.smallestOccluder", 5.0),
            ("m_OcclusionBakeSettings.smallestHole", 0.25),
            ("m_OcclusionBakeSettings.backfaceThreshold", 100.0),
        ]),
        class::PLAYER_SETTINGS => {
            fill(&[("webGLLinkerTarget", 1.0), ("allowUnsafeCode", 1.0), ("apiCompatibilityLevel", 3.0), ("scriptingRuntimeVersion", 1.0)])
        }
        218 => fill(&[("m_ScaleInLightmap", 0.0512)]),
        // All renderers
        _ if value.get("m_ScaleInLightmap").is_some() => fill_renderer(value),
        _ => {}
    }
}

/// The game has the settings for its own platform only, in one field for each class of devices.
fn fill_tier_settings(original: &Value, value: &mut Value, platform: u32) {
    let group = match platform {
        9 => 4,
        13 => 7,
        19 | 21 => 14,
        20 => 13,
        27 | 31 => 19,
        33 => 21,
        37 => 25,
        38 => 27,
        _ => 1,
    };
    for (tier, name) in ["m_TierSettings_Tier1", "m_TierSettings_Tier2", "m_TierSettings_Tier3"].into_iter().enumerate() {
        let source = original.at(name);
        if original.get(name).is_none() {
            return;
        }
        let Some(target) = push_default(value, "m_TierSettings") else {
            return;
        };
        set(target, "m_BuildTarget", group);
        set(target, "m_Tier", tier as i64);
        for (name, number) in [
            ("standardShaderQuality", 2),
            ("useReflectionProbeBoxProjection", 1),
            ("useReflectionProbeBlending", 1),
            ("useDetailNormalMap", 1),
            ("useDitherMaskForAlphaBlendedShadows", 1),
        ] {
            set(target, &format!("m_Settings.{name}"), number);
        }
        for name in
            ["renderingPath", "hdrMode", "realtimeGICPUUsage", "useHDR", "useCascadedShadowMaps", "prefer32BitShadowMaps", "enableLPPV"]
        {
            set(target, &format!("m_Settings.{name}"), source.int(name) as i32);
        }
    }
}

fn fill_renderer(value: &mut Value) {
    for (field, number) in [
        ("m_ScaleInLightmap", 1.0),
        ("m_ReceiveGI", 1.0),
        ("m_SelectedEditorRenderState", 3.0),
        ("m_MinimumChartSize", 4.0),
        ("m_AutoUVMaxDistance", 0.5),
        ("m_AutoUVMaxAngle", 89.0),
    ] {
        set(value, field, number);
    }
}

/// Fills the settings with which Unity imports a file. The asset is the class and value of the original.
pub fn fill_importer(class_id: i32, asset: Option<(i32, &Value)>, importer: &mut Value) {
    match (class_id, asset) {
        (1006, Some((asset_class, texture))) => fill_texture_importer(asset_class, texture, importer),
        (1042, Some((_, font))) => {
            set(importer, "m_FontSize", font.float("m_FontSize") as i32);
            set(importer, "m_IncludeFontData", true);
            set(importer, "m_ForceTextureCase", -2);
            set(importer, "m_AscentCalculationMode", 1);
            for (target, source) in [
                ("m_CharacterSpacing", "m_CharacterSpacing"),
                ("m_CharacterPadding", "m_CharacterPadding"),
                ("m_FontRenderingMode", "m_FontRenderingMode"),
                ("m_UseLegacyBoundsCalculation", "m_UseLegacyBoundsCalculation"),
                ("m_ShouldRoundAdvanceValue", "m_ShouldRoundAdvanceValue"),
            ] {
                set(importer, target, font.int(source) as i32);
            }
            set(importer, "m_FontNames", font.at("m_FontNames").items().to_vec());
        }
        (1020, Some((_, clip))) => {
            set(importer, "m_3D", clip.int("m_3D") as i32);
            set(importer, "m_LoadInBackground", clip.int("m_LoadInBackground") as i32);
            set(importer, "m_PreloadAudioData", clip.int("m_PreloadAudioData") as i32);
            set(importer, "m_Normalize", true);
            set(importer, "m_DefaultSettings.loadType", clip.int("m_LoadType") as i32);
            set(importer, "m_DefaultSettings.compressionFormat", clip.int("m_CompressionFormat") as i32);
            set(importer, "m_DefaultSettings.quality", 1);
            set(importer, "m_DefaultSettings.conversionMode", 0);
            set(importer, "m_DefaultSettings.sampleRateOverride", 44100);
            set(importer, "m_DefaultSettings.preloadAudioData", clip.int("m_PreloadAudioData") as i32);
        }
        (1127, _) => {
            set(importer, "m_ColorSpace", 0);
            set(importer, "m_AudioImportMode", 1);
        }
        _ => {}
    }
}

/// The settings for mipmaps and normal maps are in groups, which the types of the importer do not show.
pub fn group_fields(tree: &mut TypeNode) {
    for (group, first, last) in
        [("mipmaps", "m_MipMapMode", "m_MipMapFadeDistanceEnd"), ("bumpmap", "m_ConvertToNormalMap", "m_FlipGreenChannel")]
    {
        let find = |name: &str| tree.children.iter().position(|c| &*c.name == name);
        let last = find(last).or_else(|| if group == "bumpmap" { find("m_NormalMapFilter") } else { None });
        if let (Some(first), Some(last)) = (find(first), last)
            && first <= last
        {
            let fields = tree.children[first..=last].to_vec();
            let group = Arc::new(TypeNode::new(group.into(), group.into(), 0, fields));
            tree.children.splice(first..=last, [group]);
        }
    }
}

/// Changes the settings of a texture from which sprites are made.
pub fn fill_sprite_importer(texture: &Value, sprite: &Value, count: usize, importer: &mut Value) {
    set(importer, "m_TextureType", 8);
    set(importer, "m_SpriteExtrude", sprite.int("m_Extrude") as i32);
    set(importer, "m_SpriteMeshType", (sprite.int("m_RD.settingsRaw") >> 6 & 1) as i32);
    set(importer, "m_SpritePixelsToUnits", f64::from(sprite.float("m_PixelsToUnits")));
    let same = |name: &str| (sprite.float(&format!("m_Rect.{name}")) - sprite.float(&format!("m_RD.textureRect.{name}"))).abs() < 1e-3;
    let is_whole = count == 1 && sprite.str("m_Name") == texture.str("m_Name") && ["x", "y", "width", "height"].into_iter().all(same);
    set(importer, "m_SpriteMode", if is_whole { 1 } else { 2 });
    if count == 1 {
        set(importer, "m_Alignment", 9);
        for axis in ["x", "y"] {
            set(importer, &format!("m_SpritePivot.{axis}"), f64::from(sprite.float(&format!("m_Pivot.{axis}"))));
        }
        for side in ["x", "y", "z", "w"] {
            set(importer, &format!("m_SpriteBorder.{side}"), f64::from(sprite.float(&format!("m_Border.{side}"))));
        }
    }
}

fn fill_texture_importer(class_id: i32, texture: &Value, importer: &mut Value) {
    let size = texture.int("m_Width").max(texture.int("m_Height")).clamp(2048, 16384) as u32;
    let size = size.next_power_of_two() as i32;
    let has_mipmaps = texture.int("m_MipCount") > 1 || texture.int("m_MipMap") != 0;
    let is_linear = texture.get("m_ColorSpace").is_some() && texture.int("m_ColorSpace") == 1;
    let is_normal_map = matches!(texture.int("m_LightmapFormat"), 3 | 4);
    let numbers: &[(&str, f64)] = &[
        ("m_EnableMipMap", f64::from(u8::from(has_mipmaps))),
        ("m_sRGBTexture", f64::from(u8::from(is_linear))),
        ("m_AlphaTestReferenceValue", 0.5),
        ("m_MipMapFadeDistanceStart", 1.0),
        ("m_MipMapFadeDistanceEnd", 3.0),
        ("m_HeightScale", 0.25),
        ("m_GenerateCubemap", 6.0),
        ("m_TextureFormat", texture.int("m_TextureFormat") as f64),
        ("m_MaxTextureSize", size.into()),
        ("m_CompressionQuality", 50.0),
        ("m_SpriteMode", 1.0),
        ("m_SpriteExtrude", 1.0),
        ("m_SpriteMeshType", 0.0),
        ("m_SpritePivot.x", 0.5),
        ("m_SpritePivot.y", 0.5),
        ("m_SpritePixelsToUnits", 100.0),
        ("m_SpriteGenerateFallbackPhysicsShape", 1.0),
        ("m_AlphaUsage", 1.0),
        ("m_AlphaIsTransparency", 1.0),
        ("m_SpriteTessellationDetail", -1.0),
        ("m_TextureType", if is_normal_map { 1.0 } else { 0.0 }),
        ("m_Swizzle", 50462976.0),
        (
            "m_TextureShape",
            match class_id {
                class::CUBEMAP => 2.0,
                class::TEXTURE_2D_ARRAY | class::CUBEMAP_ARRAY => 4.0,
                class::TEXTURE_3D => 8.0,
                _ => 1.0,
            },
        ),
        ("m_IsReadable", texture.int("m_IsReadable") as f64),
        ("m_StreamingMipmaps", texture.int("m_StreamingMipmaps") as f64),
        ("m_StreamingMipmapsPriority", texture.int("m_StreamingMipmapsPriority") as f64),
    ];
    // Parts of the settings are in groups.
    for &(name, number) in numbers {
        for group in ["", "mipmaps.", "bumpmap."] {
            set(importer, &format!("{group}{name}"), number);
        }
    }
    let settings = texture.at("m_TextureSettings");
    for field in ["m_FilterMode", "m_Aniso", "m_MipBias", "m_WrapMode", "m_WrapU", "m_WrapV", "m_WrapW"] {
        if settings.get(field).is_some() {
            set(importer, &format!("m_TextureSettings.{field}"), f64::from(settings.float(field)));
        }
    }
    let list =
        ["m_PlatformSettings", "platformSettings"].into_iter().find(|name| importer.get(name).is_some()).unwrap_or("m_PlatformSettings");
    if let Some(platform) = push_default(importer, list) {
        set(platform, "m_BuildTarget", "DefaultTexturePlatform");
        for (name, number) in [
            ("m_MaxTextureSize", size),
            ("m_TextureFormat", -1),
            ("m_Format", -1),
            ("m_TextureCompression", 2),
            ("m_CompressionQuality", 50),
        ] {
            set(platform, name, number);
        }
    }
}

/// The names and versions of packages, and the names of those which are on OpenUPM
type Packages<'a> = (&'a [(String, String)], &'a [String]);

/// Files which do not come from assets of the game.
pub fn project_files(game: &Game, files: &[ProjectFile], assemblies: &[String], packages: Packages) -> Vec<ProjectFile> {
    let create = |path: &str, content: String| ProjectFile {
        path: path.to_owned(),
        kind: FileKind::Project,
        guid: hash(path, 0),
        main: None,
        objects: Vec::new(),
        content: Some(Bytes::from(content)),
        bundle: None,
    };
    let mut result = vec![create("ProjectSettings/ProjectVersion.txt", format!("m_EditorVersion: {}\n", game.version))];
    if game.version >= UnityVersion::first(2017, 2) {
        result.push(create("Packages/manifest.json", package_manifest(game.version, assemblies, packages)));
    }
    if let Some(text) = editor_build_settings(game, files) {
        result.push(create("ProjectSettings/EditorBuildSettings.asset", text));
    }
    if let Some(text) = editor_settings(game) {
        result.push(create("ProjectSettings/EditorSettings.asset", text));
    }
    result
}

fn write_editor_asset(class_id: i32, name: &str, value: &Value) -> String {
    let pointer = |_: Pointer, _: &str| "{fileID: 0}".to_owned();
    let mut writer = YamlWriter::new(&pointer);
    writer.document(class_id, 1, name, value);
    writer.text
}

/// The list of scenes in the order in which the game has them.
fn editor_build_settings(game: &Game, files: &[ProjectFile]) -> Option<String> {
    let mut value = Value::default_of(&TypeDatabase::get().editor_type(1045, game.version)?);
    for scene in files.iter().filter(|f| f.kind == FileKind::Scene && f.bundle.is_none()) {
        let entry = push_default(&mut value, "m_Scenes")?;
        set(entry, "enabled", true);
        set(entry, "path", scene.path.as_str());
        if let Some(Value::Object(_, numbers)) = entry.get_mut("guid") {
            for (number, part) in numbers.iter_mut().zip(scene.guid) {
                *number = Value::UInt(part.into());
            }
        }
    }
    Some(write_editor_asset(1045, "EditorBuildSettings", &value))
}

fn editor_settings(game: &Game) -> Option<String> {
    let mut value = Value::default_of(&TypeDatabase::get().editor_type(159, game.version)?);
    // Files are stored as text, and `.meta` files are visible.
    set(&mut value, "m_ExternalVersionControlSupport", "Visible Meta Files");
    for (name, number) in [
        ("m_SerializationMode", 2),
        ("m_SpritePackerPaddingPower", 1),
        ("m_EtcTextureCompressorBehavior", 1),
        ("m_EtcTextureFastCompressor", 1),
        ("m_EtcTextureNormalCompressor", 2),
        ("m_EtcTextureBestCompressor", 4),
        ("m_EnableTextureStreamingInEditMode", 1),
        ("m_EnableTextureStreamingInPlayMode", 1),
        ("m_AsyncShaderCompilation", 1),
        ("m_EnterPlayModeOptions", 3),
        ("m_UseLegacyProbeSampleCount", 1),
        ("m_SerializeInlineMappingsOnOneLine", 1),
        ("m_AssetPipelineMode", 1),
        ("m_CacheServerEnableDownload", 1),
        ("m_CacheServerEnableUpload", 1),
    ] {
        set(&mut value, name, number);
    }
    set(&mut value, "m_ProjectGenerationIncludedExtensions", "txt;xml;fnt;cd;asmdef;rsp;asmref");
    set(&mut value, "m_CacheServerNamespacePrefix", "default");
    Some(write_editor_asset(159, "EditorSettings", &value))
}

/// The modules of the engine, and the packages which the project uses. The code of others is a part of the exported scripts.
///
/// Unity does not open a project with modules which it does not have. The newer ones are only there if the game has them.
fn package_manifest(version: UnityVersion, assemblies: &[String], (packages, openupm): Packages) -> String {
    let mut modules = vec![
        "ai",
        "androidjni",
        "animation",
        "assetbundle",
        "audio",
        "cloth",
        "director",
        "imageconversion",
        "imgui",
        "jsonserialize",
        "particlesystem",
        "physics",
        "physics2d",
        "screencapture",
        "terrain",
        "terrainphysics",
        "tilemap",
        "ui",
        "uielements",
        "umbra",
        "unityanalytics",
        "unitywebrequest",
        "unitywebrequestassetbundle",
        "unitywebrequestaudio",
        "unitywebrequesttexture",
        "unitywebrequestwww",
        "vehicles",
        "video",
        "vr",
        "wind",
        "xr",
    ];
    if version < UnityVersion::first(2019, 1) {
        modules.retain(|m| *m != "androidjni");
    }
    if version >= UnityVersion::first(6000, 0) {
        let new = ["accessibility", "adaptiveperformance", "amd", "hierarchycore", "nvidia", "vectorgraphics"];
        let is_used = |module: &&str| assemblies.iter().any(|a| a.to_lowercase() == format!("unityengine.{module}module"));
        modules.extend(new.iter().filter(|m| is_used(m)));
        modules.sort_unstable();
    }
    let packages = packages.iter().map(|(name, version)| format!("    \"{name}\": \"{version}\""));
    let list: Vec<String> = packages.chain(modules.iter().map(|m| format!("    \"com.unity.modules.{m}\": \"1.0.0\""))).collect();
    // Unity only asks another registry for the packages which are named here.
    let scopes: Vec<String> = openupm.iter().map(|name| format!("        \"{name}\"")).collect();
    let registries = if scopes.is_empty() {
        String::new()
    } else {
        format!(
            "  \"scopedRegistries\": [\n    {{\n      \"name\": \"OpenUPM\",\n      \"url\": \"https://package.openupm.com\",\n      \"scopes\": [\n{}\n      ]\n    }}\n  ],\n",
            scopes.join(",\n")
        )
    };
    format!("{{\n{registries}  \"dependencies\": {{\n{}\n  }}\n}}\n", list.join(",\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_modules_are_only_used_with_their_versions() {
        let assemblies = ["UnityEngine.AdaptivePerformanceModule".to_owned(), "UnityEngine.CoreModule".to_owned()];
        let has = |version: &str, module: &str| package_manifest(version.parse().unwrap(), &assemblies, (&[], &[])).contains(module);
        assert!(has("6000.3.16f1", "com.unity.modules.adaptiveperformance") && has("6000.3.16f1", "com.unity.modules.xr"));
        assert!(!has("6000.3.16f1", "nvidia") && !has("6000.3.16f1", "core"));
        assert!(!has("2022.3.1f1", "adaptiveperformance"));
    }

    #[test]
    fn packages_of_openupm_need_its_registry() {
        let packages = [("com.cysharp.unitask".to_owned(), "2.5.10".to_owned()), ("com.unity.timeline".to_owned(), "1.8.9".to_owned())];
        let manifest = |openupm: &[String]| package_manifest("6000.0.1f1".parse().unwrap(), &[], (&packages, openupm));
        let text = manifest(&["com.cysharp.unitask".to_owned()]);
        let registry = text.find("https://package.openupm.com").unwrap();
        assert!(registry < text.find("\"dependencies\"").unwrap());
        assert_eq!(text.matches("\"com.cysharp.unitask\"").count(), 2);
        assert!(text.contains("\"com.unity.timeline\": \"1.8.9\""));
        assert!(!manifest(&[]).contains("scopedRegistries"));
    }
}
