# Usage:
#   .\run_all_checks.ps1                  full gate (ends with ALL_CHECKS_OK)
#   .\run_all_checks.ps1 -Only PE         PE GUI subsystem for the three EXEs
#   .\run_all_checks.ps1 -Only Isolated   single EXE copied alone to a temp dir
#   .\run_all_checks.ps1 -Only Helpers    static no-console helper-process check
[CmdletBinding()]
param(
    [ValidateSet('All', 'PE', 'Isolated', 'Helpers')]
    [string]$Only = 'All'
)

$ErrorActionPreference = 'Stop'
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$realSave = 'C:\Users\Administrator\Documents\American Truck Simulator\profiles\4B6F6C6164696B\save\autosave\game.sii'
if (Test-Path $realSave) { $env:ETS2_TEST_SAVE = $realSave }

# Native tools must not turn ordinary stderr (unittest progress, cargo warnings)
# into terminating PowerShell errors.  cmd /c merges stderr into stdout and we
# check the real exit code ourselves.
function Invoke-Checked {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][string]$Command
    )
    Write-Host "=== $Label ==="
    cmd /c "$Command 2>&1"
    if ($LASTEXITCODE -ne 0) {
        throw "$Label failed with exit code $LASTEXITCODE"
    }
}

function Stop-ToolsetProcesses {
    Get-Process -ErrorAction SilentlyContinue |
        Where-Object { $_.ProcessName -like 'ETS2_Toolset*' } |
        ForEach-Object {
            try {
                $_.Kill()
                $_.WaitForExit()
            } catch {
                Write-Host "WARN could not stop $($_.ProcessName): $($_.Exception.Message)"
            }
        }
}

function Start-And-Stop {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][string]$Exe,
        [Parameter(Mandatory = $true)][int]$Seconds
    )
    Write-Host "=== $Label ==="
    if (-not (Test-Path $Exe)) {
        throw "$Label EXE not found: $Exe"
    }
    $proc = Start-Process -FilePath $Exe -PassThru
    Start-Sleep -Seconds $Seconds
    Stop-ToolsetProcesses
    Write-Host "$Label OK pid=$($proc.Id)"
}

function Get-SettingsHash {
    param([Parameter(Mandatory = $true)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    return (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
}

# ── New regression helpers ────────────────────────────────────────────────────

# IMAGE_SUBSYSTEM_WINDOWS_GUI = 2, IMAGE_SUBSYSTEM_WINDOWS_CUI = 3.  The value
# lives at optional-header offset 0x44 for both PE32 and PE32+.
function Get-PeSubsystem {
    param([Parameter(Mandatory = $true)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "PE file not found: $Path"
    }
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $reader = $null
    try {
        if ($stream.Length -lt 0x40) { throw "PE file too small: $Path" }
        $reader = New-Object IO.BinaryReader($stream)
        [void]$stream.Seek(0, [IO.SeekOrigin]::Begin)
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "Not an MZ executable: $Path" }
        [void]$stream.Seek(0x3C, [IO.SeekOrigin]::Begin)
        $peOffset = $reader.ReadInt32()
        if ($peOffset -lt 0x40 -or $peOffset + 24 -gt $stream.Length) {
            throw "Invalid PE header offset ($peOffset): $Path"
        }
        [void]$stream.Seek($peOffset, [IO.SeekOrigin]::Begin)
        if ($reader.ReadUInt32() -ne 0x00004550) { throw "Not a PE executable: $Path" }
        [void]$reader.ReadUInt16()  # Machine
        [void]$reader.ReadUInt16()  # NumberOfSections
        [void]$reader.ReadUInt32()  # TimeDateStamp
        [void]$reader.ReadUInt32()  # PointerToSymbolTable
        [void]$reader.ReadUInt32()  # NumberOfSymbols
        $optionalSize = $reader.ReadUInt16()
        [void]$reader.ReadUInt16()  # Characteristics
        if ($optionalSize -lt 70) {
            throw "PE optional header too small ($optionalSize): $Path"
        }
        $optionalStart = $stream.Position
        $magic = $reader.ReadUInt16()
        if ($magic -notin @(0x10B, 0x20B)) {
            throw "Unsupported PE optional magic 0x$('{0:X}' -f $magic): $Path"
        }
        [void]$stream.Seek($optionalStart + 68, [IO.SeekOrigin]::Begin)
        return [int]$reader.ReadUInt16()
    } finally {
        if ($null -ne $reader) { $reader.Dispose() } else { $stream.Dispose() }
    }
}

function Assert-GuiSubsystem {
    param([Parameter(Mandatory = $true)][string[]]$Paths)
    Write-Host '=== PE GUI subsystem check ==='
    foreach ($path in $Paths) {
        $subsystem = Get-PeSubsystem -Path $path
        Write-Host ("PE_SUBSYSTEM {0} subsystem={1}" -f $path, $subsystem)
        if ($subsystem -ne 2) {
            throw "GUI subsystem regression: $path has PE subsystem $subsystem (expected 2/GUI, 3 is CONSOLE)"
        }
    }
    Write-Host 'PE_GUI_SUBSYSTEM_OK'
}

function Add-WindowProbeType {
    if ('Win32WindowProbe' -as [type]) { return }
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class Win32WindowProbe
{
    private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr hWnd, StringBuilder className, int maxCount);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr hWnd, StringBuilder title, int maxCount);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);

    public static string[] Windows(uint processId)
    {
        var found = new List<string>();
        EnumWindows(delegate(IntPtr hWnd, IntPtr lParam)
        {
            uint owner;
            GetWindowThreadProcessId(hWnd, out owner);
            if (owner == processId)
            {
                var className = new StringBuilder(256);
                GetClassName(hWnd, className, className.Capacity);
                var title = new StringBuilder(512);
                GetWindowText(hWnd, title, title.Capacity);
                found.Add(className.ToString() + "|" + title.ToString() + "|" +
                          (IsWindowVisible(hWnd) ? "visible" : "hidden"));
            }
            return true;
        }, IntPtr.Zero);
        return found.ToArray();
    }
}
'@
}

function Get-ConsoleChildren {
    param([Parameter(Mandatory = $true)][int]$OwnerPid)
    Get-CimInstance Win32_Process -Filter "ParentProcessId = $OwnerPid" -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -in @('conhost.exe', 'OpenConsole.exe', 'WindowsTerminal.exe', 'cmd.exe', 'powershell.exe', 'pwsh.exe') }
}

function Get-NewStatePath {
    param(
        [Parameter(Mandatory = $true)][string[]]$Candidates,
        [Parameter(Mandatory = $true)][hashtable]$Baseline
    )
    foreach ($candidate in $Candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $written = (Get-Item -LiteralPath $candidate).LastWriteTimeUtc
            $before = $Baseline[$candidate]
            if ($null -eq $before -or $written -gt $before) { return $candidate }
        }
    }
    return $null
}

function Test-IsolatedSingleExe {
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [int]$WaitSeconds = 20
    )
    Write-Host '=== Isolated single-file EXE check ==='
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
        throw "Isolated single-file EXE not found: $Exe"
    }

    # Only the EXE is copied: no app_settings*.json, no folder layout, and no
    # ETS2_TOOLSET_SETTINGS override.  The settings snapshot written at startup
    # is the app's own state file (persist() writes recent_saves/last_save only
    # when the startup auto-load branch selected a save).  There is no separate
    # log of the selected save, so this is the closest reliable observable state.
    $isolatedDir = Join-Path ([IO.Path]::GetTempPath()) ("ets2_rust_single_" + [guid]::NewGuid().ToString('N'))
    $isolatedExe = Join-Path $isolatedDir 'ETS2_Toolset_Rust_Single.exe'
    $generatedSettings = Join-Path $isolatedDir 'app_settings_rust.json'
    $profileSettings = Join-Path $env:USERPROFILE 'Documents\ets2_toolset_settings.json'
    $stateCandidates = @($generatedSettings, $profileSettings)
    $stateBaseline = @{}
    foreach ($candidate in $stateCandidates) {
        $stateBaseline[$candidate] = if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            (Get-Item -LiteralPath $candidate).LastWriteTimeUtc
        } else { $null }
    }
    $savedSettingsEnv = $env:ETS2_TOOLSET_SETTINGS
    $proc = $null
    try {
        New-Item -ItemType Directory -Force -Path $isolatedDir | Out-Null
        Copy-Item -LiteralPath $Exe -Destination $isolatedExe -Force
        $items = @(Get-ChildItem -LiteralPath $isolatedDir -Force)
        if ($items.Count -ne 1 -or $items[0].Name -ne 'ETS2_Toolset_Rust_Single.exe') {
            throw "Isolated folder must contain only the EXE, found: $($items.Name -join ', ')"
        }
        if (Test-Path -LiteralPath $generatedSettings) {
            throw 'Unexpected pre-existing settings file in isolated folder'
        }

        Add-WindowProbeType
        Remove-Item Env:ETS2_TOOLSET_SETTINGS -ErrorAction SilentlyContinue
        Write-Host "ISOLATED_DIR $isolatedDir"

        $proc = Start-Process -FilePath $isolatedExe -WorkingDirectory $isolatedDir -PassThru
        $deadline = (Get-Date).AddSeconds($WaitSeconds)
        $windows = @()
        $statePath = $null
        do {
            Start-Sleep -Milliseconds 500
            $proc.Refresh()
            if ($proc.HasExited) {
                throw "Isolated EXE exited early (code $($proc.ExitCode))"
            }
            $windows = @([Win32WindowProbe]::Windows([uint32]$proc.Id))
            $statePath = Get-NewStatePath -Candidates $stateCandidates -Baseline $stateBaseline
            $ready = ($windows.Count -gt 0) -and ($null -ne $statePath)
        } while (-not $ready -and (Get-Date) -lt $deadline)

        if ($windows.Count -eq 0) {
            throw 'Isolated EXE produced no top-level GUI window (console subsystem or startup failure)'
        }
        Write-Host "ISOLATED_WINDOWS $($windows -join '; ')"

        $consoleWindows = @($windows | Where-Object {
            $class = ($_ -split '\|')[0]
            $class -match 'Console' -or $class -eq 'CASCADIA_HOSTING_WINDOW_CLASS'
        })
        if ($consoleWindows.Count -gt 0) {
            throw "Console window owned by isolated EXE: $($consoleWindows -join '; ')"
        }
        $consoleChildren = @(Get-ConsoleChildren -OwnerPid $proc.Id)
        if ($consoleChildren.Count -gt 0) {
            throw "Console/helper process spawned by isolated EXE: $($consoleChildren.Name -join ', ')"
        }

        $titles = @($windows | ForEach-Object { ($_ -split '\|', 3)[1] })
        $title = $proc.MainWindowTitle
        if ([string]::IsNullOrWhiteSpace($title)) {
            $title = @($titles | Where-Object { $_ -like '*Toolset*' } | Select-Object -First 1)
        }
        Write-Host "ISOLATED_WINDOW_TITLE $title"
        # The title follows the active game (e.g. "ATS Toolset"), so accept any
        # Toolset title rather than hard-coding the ETS2 variant.
        if ($title -notlike '*Toolset*') {
            throw "Unexpected main window title: '$title'"
        }

        # The auto-load assertion needs a real save on this machine.  If the
        # user removed it, the isolated EXE check still verifies the GUI and
        # window title, but cannot verify the selected save path.
        if (-not (Test-Path -LiteralPath $realSave)) {
            Write-Host 'ISOLATED_AUTOSAVE_SKIPPED_NO_REAL_SAVE'
            Write-Host 'ISOLATED_SINGLE_EXE_OK'
            return
        }
        $state = $null
        for ($attempt = 0; $attempt -lt 10 -and $null -eq $state; $attempt++) {
            try {
                $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
            } catch {
                Start-Sleep -Milliseconds 200
            }
        }
        if ($null -eq $state) {
            throw "No readable startup state file ($statePath); cannot verify auto-loaded save"
        }
        Write-Host "ISOLATED_STATE_FILE $statePath"
        if (-not $state.prefs -or -not $state.prefs.auto_load_save) {
            throw 'Auto-load is disabled in the generated settings state'
        }
        $recent = @($state.recent_saves)
        $selected = if ($recent.Count -gt 0) { [string]$recent[0] } else { '' }
        if ([string]::IsNullOrWhiteSpace($selected)) { $selected = [string]$state.last_save }
        if ([string]::IsNullOrWhiteSpace($selected)) {
            throw 'Auto-load state has no selected save path'
        }
        if (-not (Test-Path -LiteralPath $selected -PathType Leaf)) {
            throw "Auto-load selected save does not exist: '$selected'"
        }
        if ($selected -notlike '*game.sii') {
            throw "Auto-load selected path is not a save file: '$selected'"
        }
        Write-Host "ISOLATED_AUTOSAVE $selected"
        Write-Host 'ISOLATED_SINGLE_EXE_OK'
    } finally {
        if ($null -ne $proc -and -not $proc.HasExited) {
            try {
                $proc.Kill()
                $proc.WaitForExit()
            } catch {
                Write-Host "WARN could not stop isolated EXE: $($_.Exception.Message)"
            }
        }
        Stop-ToolsetProcesses
        if ($null -eq $savedSettingsEnv) {
            Remove-Item Env:ETS2_TOOLSET_SETTINGS -ErrorAction SilentlyContinue
        } else {
            $env:ETS2_TOOLSET_SETTINGS = $savedSettingsEnv
        }
        if (Test-Path -LiteralPath $isolatedDir) {
            Remove-Item -LiteralPath $isolatedDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Get-FunctionBody {
    param(
        [Parameter(Mandatory = $true)][string]$Text,
        [Parameter(Mandatory = $true)][string]$Name
    )
    $match = [regex]::Match($Text, '(?m)^\s*(?:pub\s+)?fn\s+' + [regex]::Escape($Name) + '\s*\(')
    if (-not $match.Success) { throw "Function $Name not found in source" }
    $open = $Text.IndexOf('{', $match.Index)
    if ($open -lt 0) { throw "Function $Name has no body" }
    $depth = 0
    for ($i = $open; $i -lt $Text.Length; $i++) {
        if ($Text[$i] -eq '{') { $depth++ }
        elseif ($Text[$i] -eq '}') {
            $depth--
            if ($depth -eq 0) { return $Text.Substring($match.Index, $i - $match.Index + 1) }
        }
    }
    throw "Unbalanced braces in function $Name"
}

function Test-HelperProcesses {
    Write-Host '=== Helper process window check (static) ==='
    $srcDir = Join-Path $root 'rust_port\src'
    $ocrPath = Join-Path $srcDir 'order_import.rs'
    $appPath = Join-Path $srcDir 'app.rs'
    $dialogsPath = Join-Path $srcDir 'native_dialogs.rs'
    foreach ($path in @($ocrPath, $appPath, $dialogsPath)) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Missing source for helper check: $path"
        }
    }

    $ocrBody = Get-FunctionBody -Text (Get-Content -LiteralPath $ocrPath -Raw) -Name 'run_ocr'
    if ($ocrBody -notmatch 'Command::new\("powershell\.exe"\)') {
        throw 'OCR helper no longer uses powershell.exe'
    }
    if ($ocrBody -notmatch 'creation_flags\(CREATE_NO_WINDOW\)') {
        throw 'OCR PowerShell helper is missing CREATE_NO_WINDOW'
    }
    Write-Host 'OCR_HELPER_NO_WINDOW_OK'

    $dialogsBody = Get-FunctionBody -Text (Get-Content -LiteralPath $dialogsPath -Raw) -Name 'open_url_result'
    if ($dialogsBody -notmatch 'ShellExecuteW') {
        throw 'open_url_result does not use ShellExecuteW'
    }
    $appText = Get-Content -LiteralPath $appPath -Raw
    $launchBody = Get-FunctionBody -Text $appText -Name 'launch_game'
    if ($launchBody -notmatch '(ShellExecuteW|native_dialogs::|hide_console)') {
        throw 'Game launch path has no ShellExecuteW/native_dialogs/hide_console guard'
    }
    Write-Host 'GAME_LAUNCH_NO_FLASH_OK'

    # Any cmd/PowerShell child must suppress its console within the next lines.
    foreach ($file in (Get-ChildItem -LiteralPath $srcDir -Filter *.rs)) {
        $lines = @(Get-Content -LiteralPath $file.FullName)
        for ($i = 0; $i -lt $lines.Count; $i++) {
            if ($lines[$i] -match 'Command::new\("(?:cmd|powershell\.exe|pwsh\.exe)"\)') {
                $end = [Math]::Min($i + 12, $lines.Count - 1)
                $window = @($lines[$i..$end]) -join "`n"
                if ($window -notmatch 'hide_console|CREATE_NO_WINDOW') {
                    throw "cmd/PowerShell spawn without console suppression: $($file.Name):$($i + 1)"
                }
            }
        }
    }
    Write-Host 'HELPER_PROCESSES_NO_FLASH_OK'
}

$pythonFiles = (Get-ChildItem (Join-Path $root 'src') -Filter *.py).FullName +
               (Get-ChildItem (Join-Path $root 'tests') -Filter *.py).FullName
$cargo = Join-Path $root 'rust_port\Cargo.toml'
$sourceSettings = Join-Path $root 'src\app_settings.json'
$rustSourceSettings = Join-Path $root 'rust_port\app_settings.json'
$folderDir = Join-Path $root 'dist\ETS2_Toolset_Rust'
$folderExe = Join-Path $folderDir 'ETS2_Toolset_Rust.exe'
$folderSettings = Join-Path $folderDir 'app_settings_rust.json'
$singleExe = Join-Path $root 'dist\ETS2_Toolset_Rust_Single.exe'
$singleSettings = Join-Path $root 'dist\app_settings_rust.json'
$buildExe = Join-Path $root 'rust_port\target\release\ETS2_Toolset_Rust.exe'

Stop-ToolsetProcesses

if ($Only -ne 'All') {
    switch ($Only) {
        'PE'       { Assert-GuiSubsystem -Paths @($buildExe, $folderExe, $singleExe) }
        'Isolated' { Test-IsolatedSingleExe -Exe $singleExe }
        'Helpers'  { Test-HelperProcesses }
    }
    Write-Host 'SELECTED_CHECK_OK'
    exit 0
}

Invoke-Checked '1/15 Python compile' "python -m py_compile $($pythonFiles -join ' ')"
Invoke-Checked '2/15 Python unit tests' "python -m unittest discover -s $root\tests"
Invoke-Checked '3/15 Python GUI smoke' "python $root\tests\gui_smoke_ui.py"
Invoke-Checked '4/15 Python real-save smoke' "python $PSScriptRoot\real_save_smoke.py"
Invoke-Checked '5/15 Regenerate parity fixtures' "python $PSScriptRoot\gen_fixtures.py"
Invoke-Checked '6/15 Rust unit + parity tests' "cargo test --manifest-path $cargo"
Invoke-Checked '7/15 Rust decoder on the real save' "cargo test --manifest-path $cargo --lib real_save_roundtrip_when_env_var_set -- --nocapture"
Invoke-Checked '8/15 Rust release build' "cargo build --release --manifest-path $cargo"

Write-Host '=== 9/15 Sync packaged Rust copies ==='
New-Item -ItemType Directory -Force -Path $folderDir | Out-Null
# Rust settings are packaged defaults, not user data (unlike the Python
# settings guarded below).  Keeping them identical prevents the folder and
# single EXEs from opening with different themes.
Copy-Item -LiteralPath $rustSourceSettings -Destination $folderSettings -Force
Copy-Item -LiteralPath $rustSourceSettings -Destination $singleSettings -Force
Copy-Item -LiteralPath $buildExe -Destination $folderExe -Force
Copy-Item -LiteralPath $buildExe -Destination $singleExe -Force
Write-Host 'RUST_DIST_COPIES_OK'

Assert-GuiSubsystem -Paths @($buildExe, $folderExe, $singleExe)
Test-IsolatedSingleExe -Exe $singleExe
Test-HelperProcesses

# Guard the proven Python settings while any Rust EXE runs.
$guardPaths = @(
    $sourceSettings,
    (Join-Path $root 'dist\app_settings.json'),
    (Join-Path $root 'dist\ETS2_Toolset\_internal\src\app_settings.json')
)
$beforeHashes = @{}
foreach ($path in $guardPaths) { $beforeHashes[$path] = Get-SettingsHash $path }

Start-And-Stop '10/15 Rust build EXE smoke' $buildExe 5
Start-And-Stop '11/15 Rust packaged folder smoke' $folderExe 5
Start-And-Stop '12/15 Rust packaged single smoke' $singleExe 5

Write-Host '=== 13/15 Python-settings isolation guard ==='
foreach ($path in $guardPaths) {
    $before = $beforeHashes[$path]
    $after = Get-SettingsHash $path
    if ($before -ne $after) {
        throw "Rust build modified Python settings: $path"
    }
}
Write-Host 'PYTHON_SETTINGS_UNCHANGED_OK'

Start-And-Stop '14/15 Python onedir EXE smoke' (Join-Path $root 'dist\ETS2_Toolset\ETS2_Toolset.exe') 4
Start-And-Stop '15/15 Python single-file EXE smoke' (Join-Path $root 'dist\ETS2_Toolset_Single.exe') 5

Stop-ToolsetProcesses
# EXE smokes persist their state; keep the packaged defaults (including the
# selected game) identical to the source after every gate run.
Copy-Item -LiteralPath $rustSourceSettings -Destination $folderSettings -Force
Copy-Item -LiteralPath $rustSourceSettings -Destination $singleSettings -Force
Write-Host 'ALL_CHECKS_OK'
