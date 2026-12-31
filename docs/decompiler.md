# Decompiler

The crate `ripper-code` turns the code of a game into C#. Both kinds of games use the same steps after the first one:

```mermaid
flowchart LR
    A[".NET assemblies"] -->|dotnet, il| S[stack]
    S --> G[Graph]
    B[global-metadata.dat and ARM64 program] -->|metadata, binary, il2cpp| L[arm64 lifter]
    L --> G
    G -->|decompile| T["Statements, ast"]
    T -->|expression, source| C["C#"]
```

`model::Code` has the types and members of a game in one form, no matter where they come from. `ast` has the statements and expressions. A `Graph` contains *nodes*: statements which run one after the other, and where the method goes on after them.

## From the graph to C#

The order is in `Decompiler::read_block` and `Decompiler::decompile` (`decompile/mod.rs`).

| Step | Module | What it does |
|---|---|---|
| 1 | `stack` or `arm64` | Creates the graph |
| 2 | `machines`, `handlers` | Turns the classes for `async` and `yield` into methods again |
| 3 | `inlined`, `library` | IL2CPP only: puts calls back for methods whose code the compiler copied |
| 4 | `flow`, `split`, `switches` | Simplifies: removes helper variables, joins conditions, finds `switch` |
| 5 | `structure` | Makes nested statements: `if`, loops, `try` |
| 6 | `closures` | Puts lambda expressions and local functions back, and the variables which they share |
| 7 | `whole`, `access` | IL2CPP only: assigns whole structures instead of their fields, and uses properties instead of private fields |
| 8 | `loops` | IL2CPP only: turns `if (n >= 1) do { … } while (i < n);` into the loop it was |
| 9 | `polish` | Finds `for`, `foreach`, `using`, `lock`, `??`, texts with values and so on |
| 10 | `operators` | IL2CPP only: finds the operators of vectors in the calculations with their parts |
| 11 | `casts`, `patterns` | IL2CPP only: adds the casts which native code does not show, and writes tests as `value is Type name` |
| 12 | `rules`, `pins`, `types` | Adds conversions and whatever else C# demands |
| 13 | `variables` | Chooses names and places the declarations |

`names` and `source` then write the file, with the `using` lines it needs.

`known` runs between steps 3 and 4. Native code gives each way out of a protected part a number and compares it behind the part. The module follows these numbers and removes the ways which cannot be taken.

`needs` looks at all finished methods: if one uses a private member of another class, this member has to become `internal`. Therefore some files can only be written after all others were read.

**The order matters.** For example, awaits are only recognized after the calls of the awaiter are restored (step 3 also runs inside of step 2), and names must come last because all other steps can add variables.

## IL2CPP

Unity turns the .NET code into C++, and a compiler turns that into native code. What remains:

- `global-metadata.dat` has all names, types, signatures and texts.
- The program has the code, and tables with the addresses of methods and types. `il2cpp` finds these tables without symbols.

### The lifter

`arm64` runs the instructions of a method with values which are not known yet, and writes down what they do. A register does not contain a number but, for example, "the field `_items` of `this`" (`arm64::value::Value`).

| Module | Task |
|---|---|
| `decoder` | Instructions as `Op` |
| `blocks` | The parts of a function and the jumps between them |
| `helpers` | Finds the functions of IL2CPP itself, such as the one that creates objects, by how methods use them |
| `program`, `layout` | What addresses mean, and where fields are in the memory |
| `lifter` | Runs the blocks and joins the values at their starts |
| `execute`, `memory`, `calls`, `vectors`, `structs` | What instructions do |
| `walks` | Loops which count addresses instead of indices |
| `division` | Divisions, which processors do as multiplications with large numbers |
| `pads`, `regions` with `unwind` | `catch` and `finally`, from the tables for exceptions |
| `splice` | Parts of methods which the compiler moved into functions of their own |
| `cleanup` | Removes what is only there because of the registers |

**Joins.** If two blocks lead to a third one with different values in a register, the register gets a variable there. Loops are the reason why this has to be repeated: the values at the end of a loop are only known after it was run. `lifter` runs all blocks until the values at their starts no longer change.

**Attempts.** Some code is easier to read if a function is put into the method, or if a block gets a copy for each jump to it. `lift` notices this while it runs and starts again with a `FlowChange`.

**Gaps.** A place which is not understood does not lose the method. The error is noted, the value becomes `Expr::Unknown`, and the code goes on. It is written as `/* reason */ default(T)`.

**Generic code.** Reference types share one version of the code, which is compiled for `object`. Enumerations share the one for their number. Code which is shared by all types handles values by their address and is only read if no parameter or result depends on that.

### Calls which the compiler removed

Compilers copy short methods into their callers. The result would use private fields of other classes. `inlined` reverses this:

1. It finds a private member of another class: the *anchor*.
2. It takes the methods of that class which use the member, and lifts them too.
3. It compares their code with the code around the anchor. Parameters stand for any value.
4. If all of it fits, a call replaces the code. Each replacement must reduce the uses of the anchor, so this always comes to an end.

`library` does the same for `List<T>.Add` and `List<T>.Clear`, whose code is changed too much for a comparison.

## Lua

`ripper-lua` has its own decompiler, because the code of Lua is much simpler. `unlock` removes a protection, `chunk` reads the functions of a file, and `op` brings the instructions of all versions into one form. `decompile` then creates the statements directly from the instructions, without a graph: the compiler of Lua writes loops and conditions always in the same way.

Without the names of variables it is not clear whether a register is a variable. `decompile` starts without variables, and adds one when a value is used in a way which an expression cannot be. Then it reads the block again from the place where the variable starts.

## What can go wrong

- **An instruction with a wrong meaning gives wrong code without a gap.** Once, large constants were wrong because one instruction shifted them twice. Compare numbers and texts with a reference after changes in `decoder` or `execute`.
- **Registers have bits, not values.** A constant in an integer register can be a `float`. It has to be converted by its bits (`constant_of`) at each place where it gets its type.
- **Results must not depend on the order** in which threads work. Incomplete layouts of types must not be stored for others, for example.
- **An exception handler which is not understood** makes a gap. It must never be left out silently.
- **A wrong match in `inlined`** hides code. It is better to leave private members in the code than to accept a match which does not fit completely. Conditions which the other code does not test must fit to the arguments of the call, and a call must replace something: once, calls which replaced nothing turned whole methods into endless loops.
- **The size of an array** is only in the number of its items after these are joined. All items have to be there, also those which are zero and which the compiler left out.

Known limits are in [status.md](status.md), the tools for finding errors in [development.md](development.md).

## Scripts which compile

Two parts make sure that the scripts of a whole project compile.

**While the code is written.** `rules` and `conform` add what C# needs and the virtual machine does not: conversions, the class of a hidden method, full names. `needs` collects private members which other files use, so that these become `internal`. `engine` replaces members of Unity which are not public by `HiddenMember`, a small class which finds them by their names. `names` knows the public types of .NET and Unity from `data/type_names.txt`, because a short name must not mean two of them. The example `type_names` creates this file from the libraries of an editor. Tools which hide names give a property and its methods different ones, so `Code::name_accessors` names the methods after the property when a game is opened.

**After the export.** `repair` compiles `data/repair.cs` with the compiler of an installed editor and runs it with the .NET of the editor. This program compiles all assemblies of the project like Unity does, and changes the smallest part around each error: a value is added, a statement becomes a comment, or at last the body of a method. It repeats this up to 14 times, because a change can cause other errors. It only gets the scripts of the export and does not change others.

Code can compile and still call the wrong method. C# prefers methods of the class itself to those of its parents, methods without type parameters to those with them, and all of these to extension methods. `rules::use_owner` and `Writer::has_own_method` compare the call with what C# would choose. A script which looks for methods that only call themselves is a quick test for this.

## Packages

`packages` compares the assemblies of a game with the packages in the folder of an installed editor. If a package has all types of the game, its code is not written. The project refers to the package instead, and assets to the GUIDs in its `.meta` files. An assembly must not be in the project and in a package, so a package is only used together with everything that it needs.

`registry` does the same for packages which Unity downloads. `data/packages.json.gz` has the names of their types, members and parameters, each with the versions which have it, and the GUIDs of their scripts. `tools/index_packages.py` writes this file from the registries. A name of the game which no version has means that the package was changed, apart from names which compilers add. Among the versions, the one with the fewest missing names is chosen, then the one with the fewest names which the game does not have, and then the last correction of that version. Packages with much native code cannot be compared, so their assemblies are in the list `DOWNLOADED`.

The check of the scripts cannot compile these packages, because not all of them are on the computer. It gets the declarations of their types from the game instead.
