# Status

State of 2026-12-31, after version 0.1.3. Change this file together with the code.

## What works

| Part | State |
|---|---|
| Game folders, APK, XAPK, OBB, IPA, asset bundles | Works |
| Encrypted asset bundles | Usual methods, if the key can be found or is given. See [below](#encrypted-asset-bundles) |
| Bundles on the server of a game | Listed, downloaded and opened, if the game has a list. See [below](#bundles-on-the-server) |
| Copying an APK from an Android device | Works with a server of `adb`. Tried with an emulator with Android 12 |
| Textures, sprites, sounds, videos, fonts, texts | Works |
| Meshes, prefabs, scenes, materials, other assets | Works |
| Scripts of Mono games | Works |
| Scripts of IL2CPP games for ARM64 | Mostly readable. The code can differ from the original |
| Scripts of IL2CPP games for other processors | Only declarations |
| Assemblies which the game loads itself | Works, also with usual encryption or another structure. See [below](#code-which-games-load-themselves) |
| Calls hidden by Obfuz | Restored, if they go over dispatch methods |
| Compiled Lua files, 5.1 to 5.4 | Works for nearly all functions. See [below](#lua) |
| Compiling all scripts of a project | Without errors, if a Unity editor is installed and the names of the game are not hidden. See [below](#compile-errors) |
| Shaders with programs for Vulkan, OpenGL, Direct3D 11 or Metal | Readable HLSL. Each pass has one variant for each keyword, or all of them. All of them compile in the editor of Unity 6 |
| Shaders of iOS games which were compiled by the tools of Apple | Only a skeleton with the properties. This has not been seen in a game yet |
| Animation clips and controllers | Written in the format of the editor. The editor loads them, and they match the original files of two projects. See [below](#animations) |
| Windows on x64, macOS on Apple silicon | Tried with games. The results are the same |
| Windows on ARM64 | Built, but not tried on such a computer |
| Linux on x64 | Tried with one game in Ubuntu 22.04 under WSL. The exported files are the same, except for the last digit of some angles which only the editor shows |
| User interfaces with a canvas | Drawn as an image in the app. Particles, UI Toolkit and shaders of the game are missing |

## Measurements

Measured with three games, so others can give other results. The figures of the two published games are from version 0.0.9. Trash Dash is the [Endless Runner Sample Game](https://github.com/Unity-Technologies/EndlessRunnerSampleGame) by Unity Technologies, built for Android. Its source is public, so everybody can check these figures.

| | Mono, Unity 6000.3 | IL2CPP ARM64, Unity 6000.3 | Trash Dash, IL2CPP ARM64, Unity 6000.3 |
|---|---|---|---|
| Methods with code | 220 229 | 130 939 | 69 226 |
| Read without gaps | 220 224 | 117 776 (89.9 %) | 62 809 (90.7 %) |
| The same for the code of the game itself | all | 7 371 of 7 444 (99.0 %) | 591 of 600 (98.5 %) |
| C# files, assemblies | 5 981, 56 | 6 137, 103 | 1 693, 26 |
| Compile errors of all scripts before the repair | 105 | 155 | 156 |
| Statements and methods which became comments | 61 and 43 | 120 and 30 | 106 and 8 |
| Compile errors after the repair | 0 | 0 | 0 |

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

### Compile errors

All scripts of a project are compiled like in Unity 6000.3: with C# 9, the .NET Framework profile, and one assembly for each `.asmdef` file. The projects of all three games were also opened in the editor itself, which compiled them without errors and loaded their assemblies. For the Mono game, this was only done with the scripts and the settings.

The errors which are left before the repair are nearly all in packages such as the Input System and the Universal Render Pipeline. In the code of each of the first two games itself, one method was changed, and none in the one of Trash Dash. The repair only makes the scripts compile: what became a comment does not run. Nothing is lost, because the comments have the code. Search for `Does not compile`.

Without an installed editor, the errors of the third line are in the project.

These figures are for restored code of all packages (`--packages game`). With original packages, which are used if possible, the project of Trash Dash has 72 instead of 1 693 C# files, and all scripts compile without a repair. Unity 6000.3 downloaded the packages and opened the project without compile errors, and no script was missing in its 177 prefabs, 3 scenes and 392 other assets.

All 9 packages of this game were recognized, 6 of them with the right version, 1 with a later and 2 with an earlier one. In a published game, 23 packages were recognized. 17 of them had the right version and 5 a later one of the same main version. For the last one, the right version is not known. Its project opened without compile errors and without missing scripts in prefabs and scenes too. Only games which were made with Unity 6000.3 were tried.

Versions before 0.0.7 only counted the errors of the scripts of the game itself, which were 23. The whole project of the IL2CPP game had 6 668 errors at that time, and the one of the Mono game 313.

Of the 13 375 calls which the original code of the game has in the compared methods, 13 131 are in the exported scripts. Most of the others are in code which the compiler changed. 17 methods miss calls without a note about it.

Four published games were compared with their original code after the changes for version 0.1.0. In the code of the games themselves, all methods are there, and 84 to 91 % of the calls. Most of the others are small methods of Unity such as `Mathf.Max`, which the compiler puts into the code. 71 to 83 methods in each game, which has 1 731 to 4 723 of them, contain a note about something that is missing.

Unity removes members which nothing uses. If an interface or an operator needs them, the repair adds them again, and they throw an exception. Search for `not found in the game`.

Two more games were tried, in which tools have hidden the names of methods and fields. Their scripts had 650 and 1 854 errors with version 0.0.7. Nearly all of them are in declarations, which the repair can only change in the cases above, so most of them stay. Since version 0.1.0, properties get their names back if only their methods have hidden names, and no type gets the name `_`, which broke all lines with `_ = value`. In a game with one such library, 352 errors before the repair became 97.

"Without gaps" means that each instruction was understood. It does not mean that the C# code is right.

Unity 2021.3 (IL2CPP, x64) was only tried for reading assets and declarations. Programs for iOS can be opened according to the format, but were not tested with a real game.

### Encrypted asset bundles

One published game with YooAsset was tried, Unity 6000.3. All of its 503 bundles are encrypted with XOR and their names, and all of them are opened, with 4 438 assets.

For the other methods, there was no game to try. Instead, the bundles of this game were encrypted again by a script in Python with other libraries: with data in front, XOR (one byte, 24 and 32 bytes, names), an addition, AES-ECB, AES-CBC, AES-CTR, and the old and new form of the Chinese version of Unity. The exported 13 204 files are the same each time. The encryption for the Chinese version was written for this test, and UnityPy decrypts it too. Real bundles of that version were not tried.

If only the first part of the files is encrypted, the place where this ends is found by trying. In files which can hardly be compressed, a wrong place is not noticed, so the place which fits most files of the game is used for all of them. A single bundle without others can therefore have some wrong bytes in an image or a sound.

### Code which games load themselves

One published game was tried, Unity 6000.3 with HybridCLR, Obfuz and Lua. Its program is for 32-bit ARM, so only the code in its files can be read completely. The assemblies there have another structure: the columns of their tables are in an order which is different for each game. The order is found from the values, for 13 assemblies in less than 0.1 seconds.

| | |
|---|---:|
| Types in `Assembly-CSharp` | 2 110 |
| Methods with code, all of which are read | 18 049 |
| Calls over dispatch methods of Obfuz, all of which are restored | 77 439 |
| Compile errors of the whole project before the repair | 7 |
| Statements which become comments | 5 |

Before the calls were restored, there were 6 568 errors. All references of prefabs, scenes and assets to scripts lead to a script. The project was compiled with the compiler of Unity, but not opened in the editor.

Other ways of encryption were only tried with a small assembly of our own: XOR, AES, and data in front. 200 other orders of the columns were tried with it too. In a small assembly alone, tables with a single row can fit to more than one order.

### Lua

The compiled files of the same game were turned into source code and compiled again with the original `luac`. Its files are for Lua 5.4, have the names of variables, and 8 bytes of each one are changed.

| | Functions | Not readable | The others: same instructions after compiling |
|---|---:|---:|---:|
| 5.4, with names | 65 769 | 5 | 99.9 % |
| 5.4, names removed, every third file | 22 178 | 4 | 99.0 % |
| 5.3, names removed, every third file | 22 178 | 4 | 98.5 % |
| 5.1, names removed, every third file | 21 990 | 17 | 98.6 % |

Different instructions do not mean different behavior, for example when a value goes over another register. The official test suites have much stranger code: between 95 and 99 % of their functions give the same instructions, and one function is not readable in 5.1, 5.2 and 5.3 each. Without names it is 90 to 96 %. A file does not always compile if it has a `goto` which jumps over the start of a variable.

### Sounds

The sounds of 21 published games, 2 204 in total, were compared with what the library of FMOD decodes, and also 182 sounds which were built with Unity 6000.3 for this: PCM, ADPCM, MP3 and Vorbis with up to eight channels and rates from 8 to 96 kHz. The WAV files have the same length and the same samples, with a difference of at most 2 of 65 536 steps. The exceptions are MP3 sounds, because the decoders for them differ a little, and MP3 sounds with three or five channels, which FMOD itself does not decode correctly.

Formats which only game consoles use are not supported, and Opus is not either.

### Bundles on the server

| List | Tried with |
|---|---|
| Addressables, binary catalog | A game with Addressables 2 and its real server: 21 of 22 bundles were downloaded, and the server does not have the last one. The project has 703 more files with them |
| Addressables, JSON catalog | Only with catalogs which the tests create |
| YooAsset 2025.8.28 | A game from which 12 bundles were removed, and a server on the same computer. The list of files is the same as the one of the whole game. Other versions are only tried with lists which the tests create |
| `AssetBundleManifest` | Two bundles which were built with Unity 6000.3, and a server on the same computer |

### Animations

The editor of Unity 6 loaded all 37 clips and 13 controllers of Trash Dash. For 8 clips, the source of the game has a file of its own. All of their curves are there, and the values differ by at most 0.00003. All controllers have the same layers, parameters, states, transitions and numbers of conditions.

Two things are not the same: curves for a position, a rotation or a scale always have all of their parts, also if the original only changes one of them. And clips of the old kind (legacy) lose the setting *Loop Time*, which Unity does not use for them.

## Known problems

**Code which games load themselves**

- Obfuz can also hide calls with delegates and encrypt constants. Both stay as they are.
- If the program of a game is not for ARM64, its other assemblies have no code, even if the game has a copy of them in its files.
- Lua files next to the bundles, in `StreamingAssets`, are not exported.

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

**Encrypted games**

- Repeated keys which are longer than about 35 bytes are only found if they are a name or a text in the game.
- Encrypted serialized files outside of bundles and encrypted `global-metadata.dat` files are not supported. The assets of such a game can be opened without its scripts.

**Bundles on the server**

- The address of the server is not found if the game gets it from its own service, or if its texts are hidden.
- Encrypted lists cannot be read.
- Games which change the addresses in their code, for example with `InternalIdTransformFunc`, load their files from other places than the shown ones.
- OBB files are not copied from Android devices.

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

1. Scripts with hidden names: names which C# accepts, methods which implement others with another name, and a repair for declarations
2. IL2CPP: the problems above, in the order of how many errors they cause, then unit tests for `arm64`
3. Shaders: geometry programs, and a real game for iOS to try
4. A preview for animations
