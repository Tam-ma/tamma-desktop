# Gives the MSI's Start menu and desktop shortcuts an explicit icon (`<install>\<app>.exe,0`) and
# the AppUserModelID the app sets for itself, as NSIS_HOOK_POSTINSTALL does for the NSIS install
# (installer-hooks.nsh). See shell-icon-refresh.wxs.
#
# The MSI runs it after Windows Installer has created its shortcuts, elevated, with the install
# folder as the current folder. It only changes `<product>.lnk` in the all-users Start menu
# folder and on the all-users desktop (the shortcuts Tauri's per-machine MSI creates), and only
# when the shortcut starts an exe in the install folder. It never creates or deletes a file.
#
#   -ProductName <name>   the shortcuts' name (the MSI passes [ProductName])
#   -LoadOnly             only define [TammaShortcut] (CI reads shortcuts with it)
param(
  [string]$ProductName,
  [switch]$LoadOnly
)
$ErrorActionPreference = 'Stop'

# `identifier` in tauri.conf.json. The app sets the same ID at startup (taskbar_identity.rs) and
# CI checks the installed shortcuts carry it.
$AppId = 'dev.tamma.desktop'

if (-not ('TammaShortcut' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;

public static class TammaShortcut
{
    [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
    private class CShellLink { }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("000214F9-0000-0000-C000-000000000046")]
    private interface IShellLinkW
    {
        void GetPath([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder file, int size, IntPtr findData, uint flags);
        void GetIDList(out IntPtr idList);
        void SetIDList(IntPtr idList);
        void GetDescription([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder name, int size);
        void SetDescription([MarshalAs(UnmanagedType.LPWStr)] string name);
        void GetWorkingDirectory([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder dir, int size);
        void SetWorkingDirectory([MarshalAs(UnmanagedType.LPWStr)] string dir);
        void GetArguments([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder args, int size);
        void SetArguments([MarshalAs(UnmanagedType.LPWStr)] string args);
        void GetHotkey(out short hotkey);
        void SetHotkey(short hotkey);
        void GetShowCmd(out int showCmd);
        void SetShowCmd(int showCmd);
        void GetIconLocation([Out, MarshalAs(UnmanagedType.LPWStr)] StringBuilder path, int size, out int index);
        void SetIconLocation([MarshalAs(UnmanagedType.LPWStr)] string path, int index);
        void SetRelativePath([MarshalAs(UnmanagedType.LPWStr)] string path, uint reserved);
        void Resolve(IntPtr hwnd, uint flags);
        void SetPath([MarshalAs(UnmanagedType.LPWStr)] string file);
    }

    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99")]
    private interface IPropertyStore
    {
        [PreserveSig] int GetCount(out uint count);
        [PreserveSig] int GetAt(uint index, out PropertyKey key);
        [PreserveSig] int GetValue(ref PropertyKey key, IntPtr value);
        [PreserveSig] int SetValue(ref PropertyKey key, IntPtr value);
        [PreserveSig] int Commit();
    }

    [StructLayout(LayoutKind.Sequential, Pack = 4)]
    private struct PropertyKey
    {
        public Guid FormatId;
        public uint PropertyId;
    }

    [DllImport("ole32.dll")]
    private static extern int PropVariantClear(IntPtr value);

    private const short VT_LPWSTR = 31;
    // A PROPVARIANT is 16 bytes on x86 and 24 on x64; its value is at offset 8 on both.
    private const int PropVariantSize = 24;
    private const int STGM_READ = 0;
    private const int STGM_READWRITE = 2;
    private const uint SLGP_RAWPATH = 4;

    // PKEY_AppUserModel_ID
    private static PropertyKey AppIdKey()
    {
        return new PropertyKey { FormatId = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"), PropertyId = 5 };
    }

    private static IShellLinkW Open(string path, int mode)
    {
        var link = (IShellLinkW)new CShellLink();
        ((IPersistFile)link).Load(path, mode);
        return link;
    }

    private static IntPtr NewPropVariant()
    {
        IntPtr value = Marshal.AllocCoTaskMem(PropVariantSize);
        for (int i = 0; i < PropVariantSize; i++) Marshal.WriteByte(value, i, 0);
        return value;
    }

    public static string Target(string path)
    {
        var buffer = new StringBuilder(32768);
        Open(path, STGM_READ).GetPath(buffer, buffer.Capacity, IntPtr.Zero, SLGP_RAWPATH);
        return buffer.ToString();
    }

    public static string IconLocation(string path)
    {
        var buffer = new StringBuilder(32768);
        int index;
        Open(path, STGM_READ).GetIconLocation(buffer, buffer.Capacity, out index);
        return buffer.ToString() + "," + index;
    }

    public static string AppId(string path)
    {
        var store = (IPropertyStore)Open(path, STGM_READ);
        IntPtr value = NewPropVariant();
        try
        {
            var key = AppIdKey();
            Marshal.ThrowExceptionForHR(store.GetValue(ref key, value));
            string id = Marshal.ReadInt16(value) == VT_LPWSTR ? Marshal.PtrToStringUni(Marshal.ReadIntPtr(value, 8)) : null;
            PropVariantClear(value);
            return id;
        }
        finally
        {
            Marshal.FreeCoTaskMem(value);
        }
    }

    public static void SetIconAndAppId(string path, string icon, int index, string appId)
    {
        var link = Open(path, STGM_READWRITE);
        link.SetIconLocation(icon, index);
        var store = (IPropertyStore)link;
        IntPtr value = NewPropVariant();
        try
        {
            Marshal.WriteInt16(value, VT_LPWSTR);
            Marshal.WriteIntPtr(value, 8, Marshal.StringToCoTaskMemUni(appId));
            var key = AppIdKey();
            int hr = store.SetValue(ref key, value);
            PropVariantClear(value);
            Marshal.ThrowExceptionForHR(hr);
            Marshal.ThrowExceptionForHR(store.Commit());
        }
        finally
        {
            Marshal.FreeCoTaskMem(value);
        }
        ((IPersistFile)link).Save(path, true);
    }
}
'@
}
if ($LoadOnly) { return }
if (-not $ProductName) { throw '-ProductName is required' }

$installDir = [IO.Path]::GetFullPath((Get-Location).ProviderPath).TrimEnd('\')
$shortcuts = @(
  (Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) "$ProductName.lnk"),
  (Join-Path ([Environment]::GetFolderPath('CommonPrograms')) "$ProductName\$ProductName.lnk")
)
foreach ($lnk in $shortcuts) {
  if (-not (Test-Path -LiteralPath $lnk)) { continue }
  $target = [TammaShortcut]::Target($lnk)
  if (-not $target -or -not $target.EndsWith('.exe', [StringComparison]::OrdinalIgnoreCase)) { continue }
  $target = [IO.Path]::GetFullPath($target)
  $folder = [IO.Path]::GetDirectoryName($target).TrimEnd('\')
  if (-not [string]::Equals($folder, $installDir, [StringComparison]::OrdinalIgnoreCase)) { continue }
  if (-not (Test-Path -LiteralPath $target)) { continue }
  [TammaShortcut]::SetIconAndAppId($lnk, $target, 0, $AppId)
  Write-Output "Updated $lnk"
}
