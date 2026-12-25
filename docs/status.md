# Status

State of 2026-12-26, version 0.0.6. Change this file together with the code.

## What works

| Part | State |
|---|---|
| Game folders, APK, XAPK, OBB, IPA, asset bundles | Works |
| Textures, sprites, sounds, videos, fonts, texts | Works |
| Meshes, prefabs, scenes, materials, other assets | Works |
| Scripts of Mono games | Works, with few compile errors |
| Scripts of IL2CPP games for ARM64 | Mostly readable, not free of errors |
| Scripts of IL2CPP games for other processors | Only declarations |
| Shaders with programs for Vulkan, OpenGL, Direct3D 11 or Metal | Readable HLSL. Each pass has one variant for each keyword, or all of them. All of them compile in the editor of Unity 6 |
| Shaders of iOS games which were compiled by the tools of Apple | Only a skeleton with the properties. This has not been seen in a game yet |
| Animation clips and controllers | Written in the format of the editor. They match the original files of a project, but were not opened in the editor yet |
| User interfaces with a canvas | Drawn as an image in the app. Particles, UI Toolkit and shaders of the game are missing |

## Measurements

Measured with one game of each kind, so other games can give other results.

| | Mono, Unity 6000.3 | IL2CPP ARM64, Unity 6000.3 |
|---|---|---|
| Methods with code | 220 229 | 130 939 |
| Read without gaps | 220 224 | 117 776 (89.9 %) |
| The same for the code of the game itself | all | 7 371 of 7 444 (99.0 %) |
| Compile errors | 195 in 6 171 files | 23 in 798 files of the game itself |

Shaders of two Android games with programs for Vulkan, and of two Windows games with programs for Direct3D 11:

| | Android 1 | Android 2 | Windows 1 | Windows 2 |
|---|---|---|---|---|
| Passes with programs | 241 | 325 | 348 | 426 |
| Decompiled | 239 | 320 | 345 | 424 |
| Errors of the HLSL compiler of Windows | 0 | 0 | 0 | 0 |
| Programs which the editor of Unity 6 cannot compile | 0 of 3 460 | not tried | 0 of 8 394 | 0 of 5 770 |
| Programs whose results change when they are made readable | 0 | 0 | 0 | 0 |

The missing passes of the Android games have no variant without instancing, or read the former content of the target. OpenGL has programs for some of them, which were only counted for the first game. The ones of the Windows games use rare instructions, such as writing to a texture.

For Direct3D, the HLSL was also compiled again, and each kind of instruction occurs about as often as in the original programs. So the reader does not mistake one instruction for another.

Of the 1 866 programs for OpenGL in the Android games, 1 846 can be read. The first game has the same shaders for Vulkan and OpenGL. With the same inputs, both forms give the same results for 424 of 468 programs. As far as checked, the others differ in the depth or the direction of the vertical axis, where the two systems are not the same.

For Metal, there was no game to try. Instead, Unity 6 built 148 shaders and materials for iOS and for Android. All 360 passes with 2 041 variants can be read, and the HLSL compiles in the editor. With the same inputs, 4 582 of 4 592 programs give the same results as the ones for Vulkan. The others compare depths in another way for Metal, or their outputs could not be matched. Unity for macOS may store Metal programs in the compiled form of Apple, which cannot be read.

The scripts of the game itself are compiled against the assemblies of the original project. 7 of the 23 errors come from these assemblies and not from the scripts. Numbers in this file before version 0.0.5 were measured with made-up assemblies and are much higher.

Of the 13 375 calls which the original code of the game has in the compared methods, 13 131 are in the exported scripts. Most of the others are in code which the compiler changed. 17 methods miss calls without a note about it.

"Without gaps" means that each instruction was understood. It does not mean that the C# code is right.

Unity 2021.3 (IL2CPP, x64) was only tried for reading assets and declarations. Programs for iOS can be opened according to the format, but were not tested with a real game.

## Known problems

**Scripts of IL2CPP games**

- Calls which the compiler removed are not always recognized. The code then uses private members, for example `List<T>._items` or `Bounds.m_Center`.
- Divisions of numbers with 64 bits by constants are shown as multiplications with large numbers.
- `float.IsNaN` and similar tests are shown as tests of bits.
- Many vector instructions, which mainly mathematical libraries use, are missing.
- Some loops are written as `do` behind an `if`, although the original is a `for` loop.

**Scripts of all games**

- `switch` statements for texts can contain a call of `ComputeStringHash`, which is not in the project.
- The keywords `__reftype` and `__arglist` are not supported. Five methods in the test game use them.

**Shaders**

- Geometry and tessellation programs are missing, and so are variants for instancing and for both eyes at once.
- For several keywords at once, the first variant which fits is used, if only one variant for each keyword is written.
- The text uses its own declarations instead of the include files of Unity.

**Export**

- Lighting data and materials which come with Unity are not always connected to the ones of the editor.

## User interfaces

Of the 515 prefabs and scenes with interfaces in three games, 461 are drawn. The others contain nothing which can be seen, as far as checked: empty texts, masks, particles, or images which the game sets later. Several screens of one game were compared with pictures of the running game by eye. Places, sizes, fonts and outlines of texts agree, except for what scripts change.

- Texts use the fonts of the game. If a letter is in none of them, a font of the system is used.
- Kerning, justified text and rare tags of TextMesh Pro are ignored.
- The size of the screen is the one which most canvases of the game are made for.

## Animations

Checked with three games:

- In a game whose project is known, all 158 curves of the 10 clips have the names, values and settings of the original files, and all 9 controllers are the same. Only constant curves differ, because games do not contain where their points were, and the places of the states in the window of the editor.
- All 897 545 points of 244 clips of another game have the times and values which AssetRipper finds.
- Machines inside of other machines, blend trees and masks of layers did not occur in these games. The first two are only covered by a unit test, masks are not tested.
- Names which cannot be found are replaced by made-up ones with the same checksum, such as `path_0x1B9C5CC6_miEgmGiEaa`. Animations work with them, because Unity compares the checksums.
- Controllers of games before Unity 5 have no states.

## Next steps

1. IL2CPP: the problems above, in the order of how many errors they cause, then unit tests for `arm64`
2. Shaders: geometry programs, and a real game for iOS to try
3. A preview for animations
