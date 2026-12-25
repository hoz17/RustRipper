# Status

State of 2026-12-25, version 0.0.2. Change this file together with the code.

## What works

| Part | State |
|---|---|
| Game folders, APK, XAPK, OBB, IPA, asset bundles | Works |
| Textures, sprites, sounds, videos, fonts, texts | Works |
| Meshes, prefabs, scenes, materials, other assets | Works |
| Scripts of Mono games | Works, with few compile errors |
| Scripts of IL2CPP games for ARM64 | Mostly readable, not free of errors |
| Scripts of IL2CPP games for other processors | Only declarations |
| Shaders with programs for Vulkan, OpenGL or Direct3D 11 | Readable HLSL, one variant for each pass. Not tried in the Unity editor yet |
| Shaders with programs only for Metal | Only a skeleton with the properties |
| Animation clips and controllers | Written in the format of the editor. They match the original files of a project, but were not opened in the editor yet |
| Prefabs of user interfaces | Exported, but not shown in the 3D view |

## Measurements

Measured with one game of each kind, so other games can give other results.

| | Mono, Unity 6000.3 | IL2CPP ARM64, Unity 6000.3 |
|---|---|---|
| Methods with code | 220 229 | 130 939 |
| Read without gaps | 220 224 | 115 677 (88.3 %) |
| The same for the code of the game itself | all | 7 251 of 7 444 (97.4 %) |
| Compile errors | 195 in 6 171 files | 603 in 798 files of the game itself |

Shaders of two Android games with programs for Vulkan, and of two Windows games with programs for Direct3D 11:

| | Android 1 | Android 2 | Windows 1 | Windows 2 |
|---|---|---|---|---|
| Passes with programs | 241 | 325 | 348 | 426 |
| Decompiled | 239 | 320 | 345 | 424 |
| Errors of the HLSL compiler of Windows | 0 | 0 | 0 | 0 |
| Programs whose results change when they are made readable | 0 | 0 | 0 | 0 |

The missing passes of the Android games have no variant without instancing, or read the former content of the target. OpenGL has programs for some of them, which were only counted for the first game. The ones of the Windows games use rare instructions, such as writing to a texture.

For Direct3D, the HLSL was also compiled again, and each kind of instruction occurs about as often as in the original programs. So the reader does not mistake one instruction for another.

Of the 1 866 programs for OpenGL in the Android games, 1 846 can be read. The first game has the same shaders for Vulkan and OpenGL. With the same inputs, both forms give the same results for 424 of 468 programs. As far as checked, the others differ in the depth or the direction of the vertical axis, where the two systems are not the same.

About half of the 603 errors come from the assemblies used for the check, which do not have the correct content, and not from the scripts.

"Without gaps" means that each instruction was understood. It does not mean that the C# code is right.

Unity 2021.3 (IL2CPP, x64) was only tried for reading assets and declarations. Programs for iOS can be opened according to the format, but were not tested with a real game.

## Known problems

**Scripts of IL2CPP games**

- Calls which the compiler removed are not always recognized. The code then uses private members, for example `List<T>._items` or `Bounds.m_Center`.
- Private members of the game which are used by other classes are not made `internal`.
- Divisions by constants are shown as multiplications with large numbers.
- `float.IsNaN` and similar tests are shown as tests of bits.
- Most vector instructions, which mainly mathematical libraries use, are missing.
- Some `async` methods keep a part of the code of the compiler at the end.

**Scripts of all games**

- `switch` statements for texts can contain a call of `ComputeStringHash`, which is not in the project.
- The keywords `__reftype` and `__arglist` are not supported. Five methods in the test game use them.

**Shaders**

- Only the variant with the fewest keywords is written. The others are missing, and so are geometry and tessellation programs.
- The text uses its own declarations instead of the include files of Unity.

**Export**

- Lighting data and materials which come with Unity are not always connected to the ones of the editor.
- `InternalsVisibleTo` is not written.

## Animations

Checked with three games:

- In a game whose project is known, all 158 curves of the 10 clips have the names, values and settings of the original files, and all 9 controllers are the same. Only constant curves differ, because games do not contain where their points were, and the places of the states in the window of the editor.
- All 897 545 points of 244 clips of another game have the times and values which AssetRipper finds.
- Machines inside of other machines, blend trees and masks of layers did not occur in these games. The first two are only covered by a unit test, masks are not tested.
- Names which cannot be found are replaced by made-up ones with the same checksum, such as `path_0x1B9C5CC6_miEgmGiEaa`. Animations work with them, because Unity compares the checksums.
- Controllers of games before Unity 5 have no states.

## Next steps

1. IL2CPP: the problems above, in the order of how many errors they cause, then unit tests for `arm64`
2. Shaders: several variants, and programs for Metal
3. A preview for user interfaces and for animations
