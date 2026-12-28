// Compiles the scripts of an exported project like the Unity editor does, and changes the code which still has errors.
//
//     dotnet repair.dll <project> <Editor/Data> <threads> <file with the paths of the scripts> <version> <packages>
//
// RustRipper compiles this file with the C# compiler of an installed editor and runs it with the .NET of the editor.
// A statement with an error becomes a comment with the code, and the rest of its method stays as it is. The body of a
// method is only replaced as a whole if this does not help. Only the scripts in the list are read and changed, because
// the folder can also have files of the user. The last folder has declarations of packages which the scripts use, but which
// are not in the project. Each line of the output starts with a word for RustRipper:
//
//     step <parts> <name>               what is done now
//     done                              a part of it is done
//     found <errors>                    the number of errors at the start
//     changed <statements> <methods>    how much was replaced
//     left <file>(<line>): <message>    an error which is still there
//     end                               everything is written
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Text;

internal static class Program
{
    private const int Rounds = 14;

    private static int s_Statements;
    private static int s_Methods;

    private static int Main(string[] args)
    {
        Console.OutputEncoding = new UTF8Encoding(false);
        // Without `..`, because paths are compared
        args[0] = Path.GetFullPath(args[0]);
        string assets = Path.Combine(args[0], "Assets");
        string data = args[1];
        var parallel = new ParallelOptions { MaxDegreeOfParallelism = Math.Max(1, int.Parse(args[2])) };
        Say("step 0 Reading scripts");
        string[] scripts = File.ReadAllLines(args[3]).Where(l => l.Length > 0).Select(l => Path.GetFullPath(Path.Combine(args[0], l))).ToArray();
        var project = new Project(assets, data, scripts, args[4], Path.GetFullPath(args[5]), parallel);
        Say($"step {project.Compilations.Count} Compiling scripts");
        int found = 0;
        var left = new ConcurrentBag<string>();
        var changed = new ConcurrentDictionary<string, SyntaxTree>();
        Parallel.ForEach(project.Compilations, parallel, compilation =>
        {
            var editor = new Editor();
            List<Diagnostic> errors = Errors(compilation.GetDiagnostics().Concat(project.Generated[compilation]));
            Interlocked.Add(ref found, errors.Count);
            for (int round = 0; round < Rounds && errors.Count > 0; round++)
            {
                var trees = new List<SyntaxTree>();
                foreach (IGrouping<SyntaxTree, Diagnostic> group in errors.Where(e => project.Scripts.Contains(e.Location.SourceTree?.FilePath)).GroupBy(e => e.Location.SourceTree))
                {
                    SyntaxTree tree = editor.Repair(compilation, group.Key, group.ToList());
                    if (tree != null)
                    {
                        compilation = compilation.ReplaceSyntaxTree(group.Key, tree);
                        changed[tree.FilePath] = tree;
                        trees.Add(tree);
                    }
                }
                if (trees.Count == 0)
                {
                    break;
                }
                // Only the changed files can have other errors, except for the last time.
                errors = Errors(trees.SelectMany(t => compilation.GetSemanticModel(t).GetDiagnostics()));
                if (errors.Count == 0)
                {
                    errors = Errors(compilation.GetDiagnostics());
                }
            }
            Interlocked.Add(ref s_Statements, editor.Statements);
            Interlocked.Add(ref s_Methods, editor.Methods);
            foreach (Diagnostic error in errors.Count > 0 ? Errors(compilation.GetDiagnostics()) : errors)
            {
                FileLinePositionSpan place = error.Location.GetLineSpan();
                string file = string.IsNullOrEmpty(place.Path) ? compilation.AssemblyName : Path.GetRelativePath(args[0], place.Path).Replace('\\', '/');
                left.Add($"{file}({place.StartLinePosition.Line + 1}): {error.Id} {error.GetMessage(System.Globalization.CultureInfo.InvariantCulture)}");
            }
            Say("done");
        });
        foreach (KeyValuePair<string, SyntaxTree> file in changed)
        {
            File.WriteAllText(file.Key, file.Value.ToString(), new UTF8Encoding(project.Marked.Contains(file.Key)));
        }
        Say($"found {found}");
        Say($"changed {s_Statements} {s_Methods}");
        foreach (string error in left.OrderBy(e => e, StringComparer.Ordinal))
        {
            Say("left " + error);
        }
        Say("end");
        return 0;
    }

    private static List<Diagnostic> Errors(IEnumerable<Diagnostic> all)
    {
        return all.Where(d => d.Severity == DiagnosticSeverity.Error).ToList();
    }

    private static void Say(string line)
    {
        lock (Console.Out)
        {
            Console.Out.WriteLine(line.Replace('\r', ' ').Replace('\n', ' '));
            Console.Out.Flush();
        }
    }
}

/// <summary>The assemblies of an exported project</summary>
internal sealed class Project
{
    public readonly List<CSharpCompilation> Compilations;

    /// <summary>The paths of the scripts, which are the only files that can be changed</summary>
    public readonly HashSet<string> Scripts;

    /// <summary>The messages of the code generators for each compilation</summary>
    public readonly Dictionary<CSharpCompilation, IEnumerable<Diagnostic>> Generated = new Dictionary<CSharpCompilation, IEnumerable<Diagnostic>>();

    /// <summary>Files which start with a byte order mark</summary>
    public readonly HashSet<string> Marked = new HashSet<string>();

    private readonly List<ISourceGenerator> m_Generators;
    private readonly CSharpParseOptions m_Options;
    private readonly Dictionary<string, CSharpCompilation> m_Done = new Dictionary<string, CSharpCompilation>();
    private readonly Dictionary<string, List<string>> m_References = new Dictionary<string, List<string>>();
    private readonly ConcurrentDictionary<string, ConcurrentBag<SyntaxTree>> m_Trees = new ConcurrentDictionary<string, ConcurrentBag<SyntaxTree>>();
    private readonly Dictionary<string, MetadataReference> m_Libraries = new Dictionary<string, MetadataReference>(StringComparer.OrdinalIgnoreCase);

    public Project(string assets, string data, string[] scripts, string editorVersion, string packages, ParallelOptions parallel)
    {
        Scripts = new HashSet<string>(scripts);
        AddLibraries(assets, data, UnusedModules(assets, data));
        var folders = new Dictionary<string, string>();
        // The code of packages is not checked, because it is not in the project.
        var foreign = new HashSet<string>();
        foreach (string file in new[] { assets, packages }.SelectMany(f => Directory.GetFiles(f, "*.asmdef", SearchOption.AllDirectories)))
        {
            string text = File.ReadAllText(file);
            string name = Regex.Match(text, "\"name\"\\s*:\\s*\"([^\"]*)\"").Groups[1].Value;
            string list = Regex.Match(text, "\"references\"\\s*:\\s*\\[([^\\]]*)\\]").Groups[1].Value;
            folders[Path.GetDirectoryName(file)] = name;
            if (file.StartsWith(packages, StringComparison.Ordinal))
            {
                foreign.Add(name);
            }
            m_References[name] = Regex.Matches(list, "\"([^\"]*)\"").Cast<Match>().Select(m => m.Groups[1].Value).ToList();
        }
        string version = editorVersion.Split('.')[0];
        var symbols = new List<string> { "UNITY_EDITOR", "UNITY_EDITOR_WIN", "UNITY_5_3_OR_NEWER", "NET_4_6", "CSHARP_7_3_OR_NEWER" };
        if (version.Length > 0)
        {
            symbols.Add($"UNITY_{version}");
        }
        var options = new CSharpParseOptions(LanguageVersion.CSharp9, DocumentationMode.None, SourceCodeKind.Regular, symbols);
        m_Options = options;
        m_Generators = FindGenerators(FindFolder(data, "Tools/BuildPipeline/Unity.SourceGenerators", "../BuildPipeline/Unity.SourceGenerators"));
        string[] declarations = Directory.GetFiles(packages, "*.cs", SearchOption.AllDirectories);
        Parallel.ForEach(scripts.Where(File.Exists).Concat(declarations), parallel, file =>
        {
            byte[] bytes = File.ReadAllBytes(file);
            if (bytes.Length > 2 && bytes[0] == 0xEF && bytes[1] == 0xBB)
            {
                lock (Marked)
                {
                    Marked.Add(file);
                }
            }
            SyntaxTree tree = CSharpSyntaxTree.ParseText(File.ReadAllText(file), options, file);
            m_Trees.GetOrAdd(FindAssembly(file, file.StartsWith(packages, StringComparison.Ordinal) ? packages : assets, folders), _ => new ConcurrentBag<SyntaxTree>()).Add(tree);
        });
        // The predefined assemblies can use all others.
        string[] predefined = { "Assembly-CSharp-firstpass", "Assembly-CSharp" };
        List<string> known = folders.Values.ToList();
        foreach (string name in predefined)
        {
            if (m_Trees.ContainsKey(name))
            {
                m_References[name] = known.ToList();
                known.Add(name);
            }
        }
        Compilations = m_References.Keys.Where(name => !foreign.Contains(name)).ToList().Select(Create).Where(c => c != null).ToList();
    }

    private static string FindAssembly(string file, string assets, Dictionary<string, string> folders)
    {
        for (string folder = Path.GetDirectoryName(file); folder != null && folder.Length >= assets.Length; folder = Path.GetDirectoryName(folder))
        {
            if (folders.TryGetValue(folder, out string name))
            {
                return name;
            }
        }
        string path = file.Replace('\\', '/');
        return path.Contains("/Assembly-CSharp-firstpass/") || path.Contains("/Assets/Plugins/") ? "Assembly-CSharp-firstpass" : "Assembly-CSharp";
    }

    /// <summary>The first of some folders which exists. The editor for the Mac has other ones.</summary>
    private static string FindFolder(string data, params string[] places)
    {
        return places.Select(p => Path.Combine(data, p)).FirstOrDefault(Directory.Exists) ?? Path.Combine(data, places[0]);
    }

    /// <summary>The modules of the engine which the project does not use, like `UnityEngine.VehiclesModule`. Unity hides them.</summary>
    private static HashSet<string> UnusedModules(string assets, string data)
    {
        const string Prefix = "com.unity.modules.";
        var unused = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        string packages = FindFolder(data, "Resources/PackageManager/BuiltInPackages", "../PackageManager/BuiltInPackages");
        string manifest = Path.Combine(assets, "../Packages/manifest.json");
        if (!Directory.Exists(packages) || !File.Exists(manifest))
        {
            return unused;
        }
        IEnumerable<string> Names(string file) => Regex.Matches(File.ReadAllText(file), "\"(com\\.unity\\.[^\"]*)\"\\s*:").Cast<Match>().Select(m => m.Groups[1].Value);
        var used = new HashSet<string>();
        var next = new Stack<string>(Names(manifest));
        while (next.Count > 0)
        {
            string name = next.Pop();
            string package = Path.Combine(packages, name, "package.json");
            if (used.Add(name) && File.Exists(package))
            {
                foreach (string other in Names(package))
                {
                    next.Push(other);
                }
            }
        }
        foreach (string folder in Directory.GetDirectories(packages, Prefix + "*"))
        {
            string name = Path.GetFileName(folder);
            if (!used.Contains(name))
            {
                unused.Add($"UnityEngine.{name.Substring(Prefix.Length)}Module");
            }
        }
        return unused;
    }

    private void AddLibraries(string assets, string data, HashSet<string> unused)
    {
        string api = new[] { "UnityReferenceAssemblies/unity-4.8-api", "MonoBleedingEdge/lib/mono/4.7.1-api" }
            .Select(p => Path.Combine(data, p)).First(Directory.Exists);
        IEnumerable<string> files = Directory.GetFiles(api, "*.dll")
            .Concat(Directory.GetFiles(Path.Combine(api, "Facades"), "*.dll"))
            .Concat(Directory.GetFiles(Path.Combine(data, "Managed/UnityEngine"), "*.dll"))
            .Concat(Directory.GetFiles(assets, "*.dll", SearchOption.AllDirectories));
        foreach (string file in files)
        {
            try
            {
                AssemblyName.GetAssemblyName(file);
                string name = Path.GetFileNameWithoutExtension(file);
                if (!m_Libraries.ContainsKey(name) && !unused.Contains(name))
                {
                    m_Libraries.Add(name, MetadataReference.CreateFromFile(file));
                }
            }
            catch (BadImageFormatException)
            {
                // A native library
            }
        }
    }

    private CSharpCompilation Create(string name)
    {
        if (m_Done.TryGetValue(name, out CSharpCompilation known))
        {
            return known;
        }
        m_Done[name] = null;
        if (!m_Trees.TryGetValue(name, out ConcurrentBag<SyntaxTree> trees))
        {
            return null;
        }
        IEnumerable<MetadataReference> own = m_References[name].Where(r => m_References.ContainsKey(r)).Select(Create)
            .Where(c => c != null).Select(c => (MetadataReference)c.ToMetadataReference());
        var options = new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary, allowUnsafe: true, concurrentBuild: false);
        IEnumerable<MetadataReference> libraries = m_Libraries.Where(l => !m_Trees.ContainsKey(l.Key)).Select(l => l.Value);
        CSharpCompilation result = CSharpCompilation.Create(name, trees.OrderBy(t => t.FilePath, StringComparer.Ordinal), libraries.Concat(own), options);
        IEnumerable<Diagnostic> messages = Array.Empty<Diagnostic>();
        if (m_Generators.Count > 0)
        {
            GeneratorDriver driver = CSharpGeneratorDriver.Create(m_Generators, null, m_Options);
            driver.RunGeneratorsAndUpdateCompilation(result, out Compilation updated, out var diagnostics);
            result = (CSharpCompilation)updated;
            messages = diagnostics;
        }
        Generated[result] = messages;
        m_Done[name] = result;
        return result;
    }

    /// <summary>The editor adds code to some classes, for example to those for UI Toolkit.</summary>
    private static List<ISourceGenerator> FindGenerators(string folder)
    {
        var result = new List<ISourceGenerator>();
        foreach (string file in Directory.Exists(folder) ? Directory.GetFiles(folder, "*.dll") : Array.Empty<string>())
        {
            try
            {
                foreach (Type type in Assembly.LoadFrom(file).GetTypes().Where(t => t.IsDefined(typeof(GeneratorAttribute), false)))
                {
                    object generator = Activator.CreateInstance(type);
                    result.Add(generator as ISourceGenerator ?? ((IIncrementalGenerator)generator).AsSourceGenerator());
                }
            }
            catch (Exception)
            {
                // The scripts can be checked without it.
            }
        }
        return result;
    }
}

/// <summary>Changes the files of one assembly</summary>
internal sealed class Editor
{
    public int Statements;
    public int Methods;

    /// <summary>How often each member was changed, by its file and its number in it</summary>
    private readonly Dictionary<(string, int), int> m_Changes = new Dictionary<(string, int), int>();

    /// <summary>The types which already got the missing members of their interfaces</summary>
    private readonly HashSet<string> m_Completed = new HashSet<string>();

    /// <summary>After so many changes in one method, its whole body is replaced.</summary>
    private const int Patience = 5;

    private const string Failure = "throw new System.NotImplementedException(\"This code could not be restored.\");";

    /// <summary>The file with changes for all errors, or null if there is nothing to change</summary>
    public SyntaxTree Repair(CSharpCompilation compilation, SyntaxTree tree, List<Diagnostic> errors)
    {
        SyntaxNode root = tree.GetRoot();
        List<SyntaxNode> members = root.DescendantNodes(n => !(n is BlockSyntax)).Where(IsMember).ToList();
        SemanticModel model = compilation.GetSemanticModel(tree);
        var changes = new Dictionary<TextSpan, string>();
        var counted = new HashSet<(string, int)>();
        foreach (Diagnostic error in errors)
        {
            TextSpan span = error.Location.SourceSpan;
            SyntaxNode node = root.FindNode(span, getInnermostNodeForTie: true);
            SyntaxNode member = node.AncestorsAndSelf().FirstOrDefault(IsMember);
            int count = 0;
            if (member != null)
            {
                (string, int) key = (tree.FilePath, members.IndexOf(member));
                m_Changes.TryGetValue(key, out count);
                if (counted.Add(key))
                {
                    m_Changes[key] = count + 1;
                }
            }
            (TextSpan, string)? change = count < Patience ? Change(model, error, node, member) : null;
            change ??= Replace(member, error, node);
            if (change.HasValue)
            {
                changes[change.Value.Item1] = change.Value.Item2;
            }
        }
        // The larger one of two changes at the same place contains the other one.
        var final = new List<TextChange>();
        foreach (KeyValuePair<TextSpan, string> change in changes.OrderByDescending(c => c.Key.Length))
        {
            bool isFree = !final.Any(f => f.Span.IntersectsWith(change.Key));
            if (isFree)
            {
                final.Add(new TextChange(change.Key, change.Value));
            }
        }
        if (final.Count == 0)
        {
            return null;
        }
        SourceText text = tree.GetText().WithChanges(final.OrderBy(c => c.Span.Start));
        return CSharpSyntaxTree.ParseText(text.ToString(), (CSharpParseOptions)tree.Options, tree.FilePath);
    }

    /// <summary>Everything with its own code</summary>
    private static bool IsMember(SyntaxNode node)
    {
        return node is BaseMethodDeclarationSyntax || node is AccessorDeclarationSyntax || node is BaseFieldDeclarationSyntax
            || node is PropertyDeclarationSyntax property && (property.ExpressionBody != null || property.Initializer != null)
            || node is IndexerDeclarationSyntax indexer && indexer.ExpressionBody != null;
    }

    private static BlockSyntax Body(SyntaxNode member)
    {
        return member is BaseMethodDeclarationSyntax method ? method.Body : (member as AccessorDeclarationSyntax)?.Body;
    }

    /// <summary>The smallest change which removes an error</summary>
    private (TextSpan, string)? Change(SemanticModel model, Diagnostic error, SyntaxNode node, SyntaxNode member)
    {
        AttributeListSyntax attribute = node.AncestorsAndSelf().OfType<AttributeListSyntax>().FirstOrDefault();
        if (attribute == null && !error.Id.StartsWith("CS", StringComparison.Ordinal))
        {
            // A code generator cannot use the class or member.
            MemberDeclarationSyntax target = node.AncestorsAndSelf().OfType<MemberDeclarationSyntax>().FirstOrDefault();
            attribute = target?.AttributeLists.FirstOrDefault(l => l.ToString().Contains("Uxml"));
        }
        if (attribute != null)
        {
            Statements++;
            return (attribute.Span, $"/* {Escape(attribute)} */");
        }
        BlockSyntax body = Body(member);
        switch (error.Id)
        {
            // The parent has no constructor without parameters.
            case "CS7036":
            case "CS1729":
                if (node is ConstructorDeclarationSyntax own && own.Initializer == null)
                {
                    string values = Values(model.GetDeclaredSymbol(own)?.ContainingType.BaseType, own);
                    return values == null ? null : ((TextSpan, string)?)(new TextSpan(own.ParameterList.Span.End, 0), " : base" + values);
                }
                if (node is ClassDeclarationSyntax type)
                {
                    string values = Values(model.GetDeclaredSymbol(type)?.BaseType, type);
                    string start = "\n" + Indent(type) + "    ";
                    string code = $"{start}public {type.Identifier}() : base{values}{start}{{{start}}}\n";
                    return values == null ? null : ((TextSpan, string)?)(new TextSpan(type.OpenBraceToken.Span.End, 0), code);
                }
                break;
            // Unity removes members which nothing uses, but C# needs them.
            case "CS0535":
                return AddInterfaceMembers(model, node.AncestorsAndSelf().OfType<TypeDeclarationSyntax>().FirstOrDefault());
            case "CS0216":
                return AddOperator(node.AncestorsAndSelf().OfType<OperatorDeclarationSyntax>().FirstOrDefault());
            // A variable without a value
            case "CS0165":
            case "CS0170":
            case "CS8174":
                return AddValue(node, body);
            case "CS0177":
            case "CS0269":
                return AddOutValues(member, body);
            case "CS0171":
            case "CS0188":
            case "CS0843":
                return Start(body, "this = default;");
            case "CS0161":
            case "CS8070":
                if (error.Id == "CS0161" && body != null && body.Span.Contains(error.Location.SourceSpan) == false)
                {
                    return (new TextSpan(body.CloseBraceToken.SpanStart, 0), "    " + Failure + "\n" + Indent(body));
                }
                break;
        }
        ConstructorInitializerSyntax initializer = node.AncestorsAndSelf().OfType<ConstructorInitializerSyntax>().FirstOrDefault();
        if (initializer != null)
        {
            return Initialize(model, initializer);
        }
        StatementSyntax statement = node.AncestorsAndSelf().OfType<StatementSyntax>().FirstOrDefault();
        if (statement == null || statement == body || member is BaseFieldDeclarationSyntax)
        {
            return RemoveValue(node);
        }
        return ChangeStatement(error, node, statement);
    }

    private (TextSpan, string)? ChangeStatement(Diagnostic error, SyntaxNode node, StatementSyntax statement)
    {
        string code = $"// Does not compile ({error.Id}): {Line(statement)}";
        string next = code + "\n" + Indent(statement);
        switch (statement)
        {
            case ExpressionStatementSyntax _:
                Statements++;
                // The statement can be the only one of an `if` or a label.
                return (statement.Span, statement.Parent is BlockSyntax ? code : next + ";");
            case ReturnStatementSyntax result when result.Expression != null && !(result.Expression is RefExpressionSyntax):
                Statements++;
                return (statement.Span, next + "return default;");
            case ReturnStatementSyntax _:
            case ThrowStatementSyntax _:
                Statements++;
                return (statement.Span, next + Failure);
            case LocalDeclarationStatementSyntax local:
                VariableDeclarationSyntax declaration = local.Declaration;
                if (declaration.Variables.Count != 1 || declaration.Type is RefTypeSyntax || declaration.Type.Span.IntersectsWith(node.Span) && node.Span.Length <= declaration.Type.Span.Length)
                {
                    return null;
                }
                VariableDeclaratorSyntax variable = declaration.Variables[0];
                if (variable.Initializer == null || local.IsConst)
                {
                    return null;
                }
                Statements++;
                return (statement.Span, $"{next}{declaration.Type} {variable.Identifier} = default({declaration.Type});");
            case IfStatementSyntax choice when choice.Condition.Span.Contains(node.Span):
                return Condition(choice.Condition);
            case WhileStatementSyntax loop when loop.Condition.Span.Contains(node.Span):
                return Condition(loop.Condition);
            case DoStatementSyntax loop when loop.Condition.Span.Contains(node.Span):
                return Condition(loop.Condition);
            case ForStatementSyntax loop when loop.Condition != null && loop.Condition.Span.Contains(node.Span):
                return Condition(loop.Condition);
            default:
                return null;
        }
    }

    private (TextSpan, string)? Condition(ExpressionSyntax condition)
    {
        Statements++;
        return (condition.Span, $"/* Does not compile: {Escape(condition)} */ default(bool)");
    }

    /// <summary>The value of a field or property is not needed to compile.</summary>
    private (TextSpan, string)? RemoveValue(SyntaxNode node)
    {
        EqualsValueClauseSyntax value = node.AncestorsAndSelf().OfType<EqualsValueClauseSyntax>().LastOrDefault();
        if (value == null || value.Ancestors().OfType<StatementSyntax>().Any())
        {
            return null;
        }
        Statements++;
        if (value.Parent is ParameterSyntax)
        {
            return (value.Span, $"/* {Escape(value)} */");
        }
        return (value.Span, $"= default /* Does not compile: {Escape(value.Value)} */");
    }

    /// <summary>All members of interfaces which a type does not have, at its end</summary>
    private (TextSpan, string)? AddInterfaceMembers(SemanticModel model, TypeDeclarationSyntax type)
    {
        INamedTypeSymbol symbol = type == null ? null : model.GetDeclaredSymbol(type);
        if (symbol == null || !m_Completed.Add(symbol.ToDisplayString()))
        {
            return null;
        }
        int place = type.CloseBraceToken.SpanStart;
        string start = "\n" + Indent(type) + "    ";
        string body = $"{{ {Failure} }}";
        string Name(ITypeSymbol other) => other.ToMinimalDisplayString(model, place);
        string Parameters(IEnumerable<IParameterSymbol> parameters) => string.Join(", ", parameters.Select(p =>
        {
            string kind = p.RefKind switch { RefKind.None => "", RefKind.Ref => "ref ", RefKind.Out => "out ", _ => "in " };
            return $"{kind}{Name(p.Type)} {EscapeName(p.Name)}";
        }));
        var members = new List<string>();
        foreach (ISymbol missing in symbol.AllInterfaces.SelectMany(i => i.GetMembers()))
        {
            if (!missing.IsAbstract || missing.IsStatic || symbol.FindImplementationForInterfaceMember(missing) != null)
            {
                continue;
            }
            if (new[] { missing.ContainingType }.Concat(TypesOf(missing)).Any(IsUnknown))
            {
                continue;
            }
            string owner = Name(missing.ContainingType) + ".";
            switch (missing)
            {
                case IMethodSymbol { MethodKind: MethodKind.Ordinary, ReturnsByRef: false, ReturnsByRefReadonly: false } method:
                    string types = method.IsGenericMethod ? $"<{string.Join(", ", method.TypeParameters.Select(t => t.Name))}>" : "";
                    members.Add($"{Name(method.ReturnType)} {owner}{EscapeName(method.Name)}{types}({Parameters(method.Parameters)}) {body}");
                    break;
                case IPropertySymbol { ReturnsByRef: false, ReturnsByRefReadonly: false } property:
                    string name = property.IsIndexer ? $"this[{Parameters(property.Parameters)}]" : EscapeName(property.Name);
                    string getter = property.GetMethod == null ? "" : $"get {body} ";
                    string setter = property.SetMethod == null ? "" : $"{(property.SetMethod.IsInitOnly ? "init" : "set")} {body} ";
                    members.Add($"{Name(property.Type)} {owner}{name} {{ {getter}{setter}}}");
                    break;
                case IEventSymbol @event:
                    members.Add($"event {Name(@event.Type)} {owner}{EscapeName(@event.Name)} {{ add {body} remove {body} }}");
                    break;
            }
        }
        if (members.Count == 0)
        {
            return null;
        }
        string code = string.Concat(members.Select(m => start + (m.Contains('*') ? "unsafe " : "") + m + "\n"));
        return (new TextSpan(place, 0), $"    // These members of interfaces were not found in the game.{code}{Indent(type)}");
    }

    /// <summary>The types which are needed to write a member</summary>
    private static IEnumerable<ITypeSymbol> TypesOf(ISymbol member)
    {
        return member switch
        {
            IMethodSymbol method => method.Parameters.Select(p => p.Type).Append(method.ReturnType),
            IPropertySymbol property => property.Parameters.Select(p => p.Type).Append(property.Type),
            IEventSymbol @event => new[] { @event.Type },
            _ => Array.Empty<ITypeSymbol>(),
        };
    }

    private static bool IsUnknown(ITypeSymbol type)
    {
        return type switch
        {
            IArrayTypeSymbol array => IsUnknown(array.ElementType),
            IPointerTypeSymbol pointer => IsUnknown(pointer.PointedAtType),
            INamedTypeSymbol named => named.TypeKind == TypeKind.Error || named.TypeArguments.Any(IsUnknown),
            _ => type.TypeKind == TypeKind.Error,
        };
    }

    /// <summary>The operator which must exist together with another one</summary>
    private static (TextSpan, string)? AddOperator(OperatorDeclarationSyntax other)
    {
        string[] pairs = { "<", ">", "<=", ">=", "==", "!=", "true", "false" };
        int index = other == null ? -1 : Array.IndexOf(pairs, other.OperatorToken.Text);
        if (index < 0)
        {
            return null;
        }
        string start = "\n" + Indent(other);
        string code = $"{other.Modifiers} {other.ReturnType} operator {pairs[index ^ 1]}{other.ParameterList}";
        return (new TextSpan(other.Span.End, 0), $"\n{start}// This operator was not found in the game.{start}{code}{start}{{{start}    {Failure}{start}}}");
    }

    private static string EscapeName(string name)
    {
        return SyntaxFacts.GetKeywordKind(name) == SyntaxKind.None ? name : "@" + name;
    }

    private static (TextSpan, string)? AddValue(SyntaxNode node, BlockSyntax body)
    {
        if (body == null)
        {
            return null;
        }
        SyntaxNode first = node;
        while (first is MemberAccessExpressionSyntax access)
        {
            first = access.Expression;
        }
        string name = (first as IdentifierNameSyntax)?.Identifier.Text;
        List<VariableDeclaratorSyntax> empty = body.DescendantNodes().OfType<VariableDeclaratorSyntax>()
            .Where(v => v.Initializer == null && v.Parent.Parent is LocalDeclarationStatementSyntax).ToList();
        VariableDeclaratorSyntax variable = empty.FirstOrDefault(v => v.Identifier.Text == name) ?? empty.FirstOrDefault();
        if (variable == null)
        {
            return null;
        }
        // One of the variables is missing, but the message does not always tell which one.
        return (new TextSpan(variable.Span.End, 0), " = default");
    }

    private static (TextSpan, string)? AddOutValues(SyntaxNode member, BlockSyntax body)
    {
        ParameterListSyntax parameters = (member as BaseMethodDeclarationSyntax)?.ParameterList;
        if (parameters == null || body == null)
        {
            return null;
        }
        IEnumerable<string> values = parameters.Parameters.Where(p => p.Modifiers.Any(SyntaxKind.OutKeyword)).Select(p => $"{p.Identifier} = default;");
        return Start(body, string.Join(" ", values));
    }

    private static (TextSpan, string)? Start(BlockSyntax body, string code)
    {
        if (body == null)
        {
            return null;
        }
        return (new TextSpan(body.OpenBraceToken.Span.End, 0), "\n" + Indent(body) + "    " + code);
    }

    /// <summary>Calls another constructor with values which always fit.</summary>
    private (TextSpan, string)? Initialize(SemanticModel model, ConstructorInitializerSyntax initializer)
    {
        INamedTypeSymbol type = (model.GetDeclaredSymbol(initializer.Parent) as IMethodSymbol)?.ContainingType;
        INamedTypeSymbol owner = initializer.IsKind(SyntaxKind.BaseConstructorInitializer) ? type?.BaseType : type;
        string values = Values(owner, initializer.Parent);
        if (values == null)
        {
            return null;
        }
        return (initializer.ArgumentList.Span, $"{values} /* Does not compile: {Escape(initializer.ArgumentList)} */");
    }

    /// <summary>Arguments for the shortest constructor of a type which is not the given one, or null if there is none</summary>
    private string Values(INamedTypeSymbol owner, SyntaxNode except)
    {
        IMethodSymbol target = owner?.InstanceConstructors
            .Where(c => c.DeclaredAccessibility != Accessibility.Private && c.Parameters.All(p => p.RefKind == RefKind.None))
            .Where(c => !c.DeclaringSyntaxReferences.Any(r => r.GetSyntax() == except))
            .OrderBy(c => c.Parameters.Length).FirstOrDefault();
        if (target == null)
        {
            return null;
        }
        Statements++;
        IEnumerable<string> values = target.Parameters.Select(p => $"default({p.Type.ToDisplayString(SymbolDisplayFormat.FullyQualifiedFormat)})");
        return $"({string.Join(", ", values)})";
    }

    /// <summary>Replaces the whole body of a method and keeps the code in comments.</summary>
    private (TextSpan, string)? Replace(SyntaxNode member, Diagnostic error, SyntaxNode node)
    {
        BlockSyntax body = Body(member);
        if (body == null || !body.Span.IntersectsWith(node.Span) || body.ToString().Contains(Failure) && body.Statements.Count == 1)
        {
            return null;
        }
        Methods++;
        var text = new StringBuilder();
        text.Append("{\n// Does not compile (").Append(error.Id).Append("): ").Append(error.GetMessage(System.Globalization.CultureInfo.InvariantCulture)).Append('\n');
        string[] lines = body.ToString().Replace("\r", "").Split('\n');
        string indent = lines[lines.Length - 1].Substring(0, lines[lines.Length - 1].Length - 1);
        foreach (string line in lines.Skip(1).Take(lines.Length - 2))
        {
            text.Append(indent).Append("    // ").Append(line.StartsWith(indent + "    ", StringComparison.Ordinal) ? line.Substring(indent.Length + 4) : line.TrimStart()).Append('\n');
        }
        text.Append(indent).Append("    ").Append(Failure).Append('\n').Append(indent).Append('}');
        return (body.Span, text.ToString());
    }

    /// <summary>The white space in front of a statement</summary>
    private static string Indent(SyntaxNode node)
    {
        SourceText text = node.SyntaxTree.GetText();
        string line = text.Lines.GetLineFromPosition(node.SpanStart).ToString();
        return line.Substring(0, line.Length - line.TrimStart().Length);
    }

    /// <summary>The code in one line</summary>
    private static string Line(SyntaxNode node)
    {
        return Regex.Replace(node.WithoutTrivia().ToString(), "\\s*\\n\\s*", " ");
    }

    private static string Escape(SyntaxNode node)
    {
        return Line(node).Replace("/*", "").Replace("*/", "");
    }
}
