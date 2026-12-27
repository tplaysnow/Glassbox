# Puts the icon, the version and the manifest into a finished exe:
#   tools\resources.ps1 -Exe out\Bloodbox.exe
# The icon is the one app\gui\platform\icon.blood draws (Glassbox's tile in blood red), computed here with the same
# arithmetic. Pictures from 64 pixels up are stored as PNG, which saves about 130 KB; Windows shows the same pixels.
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Name = 'Bloodbox',
    [string]$Description = "$Name Task Manager",
    [string]$Version = '0.1.0'
)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).ProviderPath

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

public static class ExeResources {
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr BeginUpdateResourceW(string file, bool deleteExisting);
    [DllImport("kernel32", SetLastError = true)] static extern bool UpdateResourceW(IntPtr h, IntPtr type, IntPtr name, ushort language, byte[] data, int size);
    [DllImport("kernel32", SetLastError = true)] static extern bool EndUpdateResourceW(IntPtr h, bool discard);

    struct Rgb { public float R, G, B; public Rgb(float r, float g, float b) { R = r; G = g; B = b; } }

    static float Unit(float v) { return v < 0f ? 0f : v > 1f ? 1f : v; }
    static Rgb Mix(Rgb a, Rgb b, float t) {
        t = Unit(t);
        return new Rgb((float)(a.R + (float)((float)(b.R - a.R) * t)), (float)(a.G + (float)((float)(b.G - a.G) * t)), (float)(a.B + (float)((float)(b.B - a.B) * t)));
    }

    static readonly float[] Pulse = { 0.19f, 0.56f, 0.36f, 0.56f, 0.44f, 0.33f, 0.54f, 0.75f, 0.62f, 0.47f, 0.68f, 0.56f, 0.81f, 0.56f };

    static float Distance(float px, float py, int i) {
        float ax = Pulse[i * 2], ay = Pulse[i * 2 + 1];
        float vx = Pulse[i * 2 + 2] - ax, vy = Pulse[i * 2 + 3] - ay, wx = px - ax, wy = py - ay;
        float t = Unit((float)((float)((float)(wx * vx) + (float)(wy * vy)) / (float)((float)(vx * vx) + (float)(vy * vy))));
        float dx = (float)(wx - (float)(t * vx)), dy = (float)(wy - (float)(t * vy));
        return (float)Math.Sqrt((float)((float)(dx * dx) + (float)(dy * dy)));
    }

    static bool Shade(float u, float v, float s, out Rgb c) {
        const float m = 0.055f, r = 0.225f, h = 0.5f - m;
        float qx = (float)(Math.Abs((float)(u - 0.5f)) - (h - r)), qy = (float)(Math.Abs((float)(v - 0.5f)) - (h - r));
        float ox = Math.Max(qx, 0f), oy = Math.Max(qy, 0f);
        float d = (float)((float)((float)Math.Sqrt((double)ox * ox + (double)oy * oy) + Math.Min(Math.Max(qx, qy), 0f)) - r);
        c = new Rgb();
        if (d > 0f) return false;
        Rgb white = new Rgb(1f, 1f, 1f), crimson = new Rgb(0.90f, 0.07f, 0.17f);
        float t = Unit((float)((float)((float)((float)(u + v) * 0.5f) - m) / (1f - 2f * m)));
        c = t < 0.55f ? Mix(new Rgb(1f, 0.36f, 0.30f), crimson, t / 0.55f) : Mix(crimson, new Rgb(0.42f, 0.01f, 0.12f), (float)(t - 0.55f) / 0.45f);
        // Glass sheen across the upper half, depth toward the bottom.
        c = Mix(c, white, (float)((float)Math.Pow(Unit((float)(1f - (float)((float)(v - m) / 0.5f))), 1.6f) * 0.30f));
        c = Mix(c, new Rgb(0.10f, 0f, 0.03f), (float)(Unit((float)((float)(v - 0.55f) / 0.4f)) * 0.3f));
        // Specular rim.
        float rim = Unit((float)(1f + (float)(d / Math.Max((float)(1.6f / s), 0.018f))));
        c = Mix(c, white, (float)(rim * (float)(0.22f + (float)(0.55f * (float)(1f - v)))));
        // Pulse line with a soft glow.
        float half = Math.Max(0.045f, (float)(0.75f / s)), dist = float.MaxValue;
        for (int i = 0; i < 6; i++) dist = Math.Min(dist, Distance(u, v, i));
        if (dist < half) c = Mix(c, white, 0.97f);
        else if (dist < (float)(half + 0.04f)) {
            float g = (float)(1f - (float)((float)(dist - half) / 0.04f));
            c = Mix(c, white, (float)((float)(g * g) * 0.28f));
        }
        return true;
    }

    /// Blue, green, red, alpha; rows from the top.
    static byte[] Draw(int n) {
        float s = n;
        byte[] o = new byte[n * n * 4];
        for (int py = 0; py < n; py++) for (int px = 0; px < n; px++) {
            float r = 0f, g = 0f, b = 0f, hits = 0f;
            for (int sy = 0; sy < 4; sy++) for (int sx = 0; sx < 4; sx++) {
                Rgb c;
                float u = (float)((float)(px + (float)((float)(sx + 0.5f) / 4f)) / s), v = (float)((float)(py + (float)((float)(sy + 0.5f) / 4f)) / s);
                if (Shade(u, v, s, out c)) { r = (float)(r + c.R); g = (float)(g + c.G); b = (float)(b + c.B); hits += 1f; }
            }
            if (hits == 0f) continue;
            int at = (py * n + px) * 4;
            o[at] = Byte(b / hits); o[at + 1] = Byte(g / hits); o[at + 2] = Byte(r / hits); o[at + 3] = Byte(hits / 16f);
        }
        return o;
    }
    static byte Byte(float v) { return (byte)(float)((float)(Unit(v) * 255f) + 0.5f); }

    static byte[] Image(int n) {
        byte[] px = Draw(n);
        MemoryStream m = new MemoryStream();
        if (n >= 64) {
            using (var b = new System.Drawing.Bitmap(n, n, System.Drawing.Imaging.PixelFormat.Format32bppArgb)) {
                var d = b.LockBits(new System.Drawing.Rectangle(0, 0, n, n), System.Drawing.Imaging.ImageLockMode.WriteOnly, b.PixelFormat);
                Marshal.Copy(px, 0, d.Scan0, px.Length);
                b.UnlockBits(d);
                b.Save(m, System.Drawing.Imaging.ImageFormat.Png);
            }
            return m.ToArray();
        }
        BinaryWriter w = new BinaryWriter(m);
        int mask = (n + 31) / 32 * 4 * n;
        w.Write(40); w.Write(n); w.Write(n * 2); w.Write((short)1); w.Write((short)32); w.Write(0); w.Write(px.Length + mask); w.Write(new byte[16]);
        for (int y = n - 1; y >= 0; y--) w.Write(px, y * n * 4, n * 4);
        w.Write(new byte[mask]);
        return m.ToArray();
    }

    /// A block of version information: length, value length, kind, name, value, children, all on 4-byte borders.
    static byte[] Block(string name, short text, byte[] value, int valueLength, params byte[][] children) {
        MemoryStream m = new MemoryStream();
        BinaryWriter w = new BinaryWriter(m);
        w.Write((short)0); w.Write((short)valueLength); w.Write(text); w.Write(Encoding.Unicode.GetBytes(name + "\0"));
        Pad(w); w.Write(value);
        foreach (byte[] c in children) { Pad(w); w.Write(c); }
        w.Seek(0, SeekOrigin.Begin); w.Write((short)m.Length);
        return m.ToArray();
    }
    static void Pad(BinaryWriter w) { while (w.BaseStream.Length % 4 != 0) w.Write((byte)0); }
    static byte[] Entry(string name, string value) { return Block(name, 1, Encoding.Unicode.GetBytes(value + "\0"), value.Length + 1); }

    static byte[] VersionInfo(string name, string description, string version) {
        Version v = new Version(version);
        uint high = (uint)(v.Major << 16 | v.Minor), low = (uint)Math.Max(v.Build, 0) << 16;
        MemoryStream m = new MemoryStream();
        BinaryWriter w = new BinaryWriter(m);
        foreach (uint x in new uint[] { 0xFEEF04BD, 0x10000, high, low, high, low, 0x3F, 0, 0x40004, 1, 0, 0, 0 }) w.Write(x);
        byte[] none = new byte[0];
        byte[] table = Block("000004b0", 1, none, 0, Entry("FileDescription", description), Entry("FileVersion", version), Entry("ProductName", name), Entry("ProductVersion", version));
        return Block("VS_VERSION_INFO", 0, m.ToArray(), 52, Block("StringFileInfo", 1, none, 0, table),
            Block("VarFileInfo", 1, none, 0, Block("Translation", 0, new byte[] { 0, 0, 0xB0, 4 }, 4)));
    }

    static void Put(IntPtr h, int type, int name, byte[] data) {
        if (!UpdateResourceW(h, (IntPtr)type, (IntPtr)name, 0, data, data.Length)) throw new Win32Exception();
    }

    public static void Write(string exe, string name, string description, string version, string manifest) {
        int[] sizes = { 16, 20, 24, 32, 40, 48, 64, 72, 96, 128 };
        byte[][] images = Array.ConvertAll(sizes, Image);
        MemoryStream m = new MemoryStream();
        BinaryWriter w = new BinaryWriter(m);
        w.Write((short)0); w.Write((short)1); w.Write((short)sizes.Length);
        for (int i = 0; i < sizes.Length; i++) {
            w.Write((byte)sizes[i]); w.Write((byte)sizes[i]); w.Write((short)0); w.Write((short)1); w.Write((short)32); w.Write(images[i].Length); w.Write((short)(i + 1));
        }
        IntPtr h = BeginUpdateResourceW(exe, true);
        if (h == IntPtr.Zero) throw new Win32Exception();
        for (int i = 0; i < sizes.Length; i++) Put(h, 3, i + 1, images[i]);
        Put(h, 14, 1, m.ToArray());
        Put(h, 16, 1, VersionInfo(name, description, version));
        Put(h, 24, 1, Encoding.UTF8.GetBytes(manifest));
        if (!EndUpdateResourceW(h, false)) throw new Win32Exception();
    }
}
'@

$manifest = '<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">' +
    '<trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>' +
    '<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>' +
    '<dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>' +
    '<dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>' +
    '</windowsSettings></application></assembly>'

# A virus scanner may still be reading the new file, so the change is made on a copy, with a few tries.
$temp = "$Exe.resources"
for ($try = 1; ; $try++) {
    Copy-Item $Exe $temp -Force
    try { [ExeResources]::Write($temp, $Name, $Description, $Version, $manifest); break }
    catch { Remove-Item $temp -Force -ErrorAction SilentlyContinue; if ($try -eq 5) { throw }; Start-Sleep -Milliseconds 300 }
}
$before = (Get-Item $Exe).Length
Move-Item $temp $Exe -Force
"{0}: {1:N0} bytes, {2:N0} of them resources" -f (Split-Path $Exe -Leaf), (Get-Item $Exe).Length, ((Get-Item $Exe).Length - $before)
