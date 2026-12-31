// The source of `example.dll`. It was compiled with `csc -target:library -optimize example.cs` of .NET Framework 4.
using System;
using System.Collections;
using System.Collections.Generic;
using System.Runtime.InteropServices;

[assembly: System.Reflection.AssemblyVersion("1.2.3.4")]

namespace Example.Animals
{
    public enum Sound { None, Bark = 5, Meow }

    [AttributeUsage(AttributeTargets.Class)]
    public class InfoAttribute : Attribute
    {
        public string Text { get; private set; }
        public int Order;
        public InfoAttribute(string text) { Text = text; }
    }

    public interface IAnimal
    {
        string Name { get; set; }
        Sound Speak(int loudness);
    }

    [Info("a dog", Order = 3)]
    public class Dog : IAnimal, IEnumerable<string>, IDisposable
    {
        public const int Legs = 4;
        private const string Greeting = "Wow";
        private static readonly int[] Sizes = { 1, 2, 3, 5, 8, 13 };
        internal protected List<string> toys = new List<string>();
        public event Action<string> Barked;
        public string Name { get; set; }

        Sound IAnimal.Speak(int loudness)
        {
            if (Barked != null) Barked(Greeting + loudness);
            return loudness > Sizes[2] ? Sound.Bark : Sound.None;
        }

        public IEnumerator<string> GetEnumerator()
        {
            foreach (string toy in toys) yield return toy;
        }

        IEnumerator IEnumerable.GetEnumerator() { return GetEnumerator(); }

        void IDisposable.Dispose() { toys.Clear(); }

        public static T Largest<T, TList>(TList items, Func<T, T, bool> isLarger = null) where T : struct where TList : class, IList<T>
        {
            T best = items[0];
            for (int i = 1; i < items.Count; i++) if (isLarger(items[i], best)) best = items[i];
            return best;
        }
    }

    [StructLayout(LayoutKind.Explicit, Pack = 1, Size = 16)]
    public struct Number
    {
        [FieldOffset(0)] public float Real;
        [FieldOffset(0)] public int Bits;
        [FieldOffset(8)] public double Large;

        public class Reader<TKey, TValue> where TKey : new()
        {
            public readonly Dictionary<TKey, TValue> Values = new Dictionary<TKey, TValue>();
            public TValue this[TKey key] { get { return Values[key]; } }
        }
    }
}

public static class Library
{
    [DllImport("native", EntryPoint = "open_file")]
    private static extern int Open(string path, out int size);

    [DllImport("native", EntryPoint = "close_file")]
    private static extern void Close(int file);

    [DllImport("other", CharSet = CharSet.Unicode)]
    internal static extern int Measure(string text);

    public static int SizeOf(string path)
    {
        int size;
        try { int file = Open(path, out size); Close(file); return file == 0 ? size : -1; }
        catch (DllNotFoundException) { return 0; }
    }
}
