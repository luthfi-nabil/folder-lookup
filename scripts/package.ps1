<#
.SYNOPSIS
    Builds the Folder Lookup release: portable .zip and, when Inno Setup is found, the Windows installer.

.DESCRIPTION
    Task B14. Run from anywhere; the script works in the app\ folder (the parent of scripts\).

    Steps
      1. Read the version from Cargo.toml and print it.
      2. Run the quality gates (cargo fmt --check, cargo clippy --all-targets -- -D warnings, cargo test),
         then cargo build --release (it must show no warnings). Stops at the first failure.
         -SkipChecks skips the fmt, clippy and test gates; the release build still runs and still must pass.
      3. Create dist\FolderLookup-<version>-x64-portable.zip: the program, README.txt, THIRD-PARTY-LICENSES.txt.
      4. Find ISCC.exe (Inno Setup 6). If found, create dist\FolderLookup-<version>-x64-setup.exe from
         installer.iss. If not found, the installer step is skipped with a message (nothing is installed).
      5. Write dist\SHA256SUMS.txt and print path, size and SHA-256 of each file.

    The script can be run again: it rebuilds dist\ files for this version and replaces them.
    It never commits, never installs software and writes only to app\dist\ (and the normal cargo target\).

.PARAMETER SkipChecks
    Skip cargo fmt --check, cargo clippy and cargo test. Use only for a quick local test of the packaging itself.

.PARAMETER SkipInstaller
    Build the portable zip only.

.PARAMETER AllowBuildWarnings
    Do not stop when cargo build --release prints warnings. For testing the packaging only; gate 1 is not met.

.PARAMETER AllowMissingLicences
    Without this switch the script STOPS, before it writes the zip or the installer, when a library has no licence
    file in its package (or no licence text could be collected at all). It prints the list of those libraries.
    Pass the switch only as a conscious choice to ship without those texts; the list is then also written into
    THIRD-PARTY-LICENSES.txt and repeated at the end of the run.

.PARAMETER IsccPath
    Full path to ISCC.exe, when it is not on PATH or in the usual Inno Setup folders.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\scripts\package.ps1
#>
[CmdletBinding()]
param(
    [switch]$SkipChecks,
    [switch]$SkipInstaller,
    [switch]$AllowBuildWarnings,
    [switch]$AllowMissingLicences,
    [string]$IsccPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ScriptDir = $PSScriptRoot
$AppDir    = (Resolve-Path (Join-Path $ScriptDir '..')).Path
$DistDir   = Join-Path $AppDir 'dist'
$ExeName   = 'folder-lookup.exe'
$ExePath   = Join-Path $AppDir "target\release\$ExeName"

function Write-Step([string]$Text) { Write-Host ""; Write-Host "== $Text" -ForegroundColor Cyan }
function Stop-Packaging([string]$Text) {
    Write-Host ""
    Write-Host "PACKAGING STOPPED: $Text" -ForegroundColor Red
    exit 1
}

# Runs a cargo command in app\, shows its output, returns the output lines. Stops the script on a non-zero exit.
function Invoke-Cargo([string]$Label, [string[]]$CargoArgs, [switch]$FailOnWarning) {
    Write-Step $Label
    $line = 'cargo ' + ($CargoArgs -join ' ')
    Write-Host "> $line"
    # cmd /c keeps cargo's stderr from turning into PowerShell errors (Windows PowerShell 5.1).
    $lines = @(& cmd.exe /c "cargo $($CargoArgs -join ' ') 2>&1")
    $code = $LASTEXITCODE
    $lines | ForEach-Object { Write-Host $_ }
    if ($code -ne 0) { Stop-Packaging "'$line' failed (exit code $code)." }
    if ($FailOnWarning -and ($lines | Where-Object { $_ -match '^\s*warning(\[|:)' })) {
        Stop-Packaging "'$line' printed warnings. Gate 1 needs a build with no warnings."
    }
    return ,$lines
}


# Collects the licence texts of the libraries in $LibraryLines (lines "name vX.Y.Z|licence" from cargo tree).
# For each library found in the Cargo registry it reads the LICENSE, LICENCE, COPYING, NOTICE and UNLICENSE files
# at the top of the package. Identical texts are printed once, with the libraries that share them.
# Returns @{ Text = <string>; Included = <count>; Missing = <names> }. Reads only; changes nothing.
function Get-LicenceTexts([string[]]$LibraryLines) {
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $roots = @(Get-ChildItem -LiteralPath (Join-Path $cargoHome 'registry\src') -Directory -ErrorAction SilentlyContinue)
    $byHash = [ordered]@{}
    $missing = New-Object System.Collections.Generic.List[string]
    $included = 0
    foreach ($line in $LibraryLines) {
        $m = [regex]::Match($line, '^(?<n>\S+) v(?<v>[^\s|]+)')
        if (-not $m.Success) { continue }
        $id = "$($m.Groups['n'].Value) $($m.Groups['v'].Value)"
        $dir = $null
        foreach ($r in $roots) {
            $candidate = Join-Path $r.FullName "$($m.Groups['n'].Value)-$($m.Groups['v'].Value)"
            if (Test-Path -LiteralPath $candidate) { $dir = $candidate; break }
        }
        $files = @()
        if ($dir) {
            $files = @(Get-ChildItem -LiteralPath $dir -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE)' } | Sort-Object Name)
        }
        if ($files.Count -eq 0) { $missing.Add($id); continue }
        $included++
        foreach ($f in $files) {
            $text = (Get-Content -LiteralPath $f.FullName -Raw -Encoding UTF8).Trim()
            $sha = [System.Security.Cryptography.SHA256]::Create()
            $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($text)))
            if (-not $byHash.Contains($hash)) { $byHash[$hash] = @{ Text = $text; Libraries = (New-Object System.Collections.Generic.List[string]) } }
            if (-not $byHash[$hash].Libraries.Contains($id)) { $byHash[$hash].Libraries.Add($id) }
        }
    }
    $sb = New-Object System.Text.StringBuilder
    foreach ($entry in $byHash.Values) {
        [void]$sb.AppendLine(('=' * 100))
        [void]$sb.AppendLine('Applies to: ' + ($entry.Libraries -join ', '))
        [void]$sb.AppendLine(('-' * 100))
        [void]$sb.AppendLine($entry.Text)
        [void]$sb.AppendLine()
    }
    return @{ Text = $sb.ToString(); Included = $included; Missing = @($missing) }
}

Push-Location $AppDir
try {
    # ---- 1. Version -------------------------------------------------------------------------------------------
    Write-Step 'Version'
    $cargoToml = Get-Content -LiteralPath (Join-Path $AppDir 'Cargo.toml') -Raw
    $pkgSection = [regex]::Match($cargoToml, '(?ms)^\[package\]\s*(.*?)(?=^\[|\z)')
    if (-not $pkgSection.Success) { Stop-Packaging 'No [package] section in Cargo.toml.' }
    $verMatch = [regex]::Match($pkgSection.Groups[1].Value, '(?m)^\s*version\s*=\s*"([^"]+)"')
    if (-not $verMatch.Success) { Stop-Packaging 'No version in the [package] section of Cargo.toml.' }
    $Version = $verMatch.Groups[1].Value
    if ($Version -notmatch '^\d+\.\d+\.\d+([-+][0-9A-Za-z.\-+]+)?$') { Stop-Packaging "Version '$Version' is not a valid x.y.z version." }
    Write-Host "Folder Lookup version $Version (from Cargo.toml)"

    # ---- 2. Quality gates and release build -------------------------------------------------------------------
    if ($SkipChecks) {
        Write-Host ""
        Write-Host 'WARNING: -SkipChecks given. fmt, clippy and test were NOT run. Do not ship this build.' -ForegroundColor Yellow
    } else {
        [void](Invoke-Cargo 'Gate 3: cargo fmt --check' @('fmt', '--check'))
        [void](Invoke-Cargo 'Gate 2: cargo clippy' @('clippy', '--all-targets', '--', '-D', 'warnings'))
        [void](Invoke-Cargo 'Gate 4: cargo test' @('test'))
    }
    if ($AllowBuildWarnings) {
        Write-Host 'WARNING: -AllowBuildWarnings given. Gate 1 (no warnings) is NOT enforced. Do not ship this build.' -ForegroundColor Yellow
        [void](Invoke-Cargo 'Gate 1: cargo build --release' @('build', '--release'))
    } else {
        [void](Invoke-Cargo 'Gate 1: cargo build --release (no warnings allowed)' @('build', '--release') -FailOnWarning)
    }
    if (-not (Test-Path -LiteralPath $ExePath)) { Stop-Packaging "Release build did not produce $ExePath." }

    # ---- 3. Portable zip --------------------------------------------------------------------------------------
    Write-Step 'Portable zip'
    New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
    $zipName = "FolderLookup-$Version-x64-portable.zip"
    $zipPath = Join-Path $DistDir $zipName
    $setupName = "FolderLookup-$Version-x64-setup.exe"
    $setupPath = Join-Path $DistDir $setupName

    # Staging folder inside dist\ (not committed); removed at the end.
    $stage = Join-Path $DistDir ("_stage-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    $readmeText = @"
Folder Lookup $Version  (Windows, 64-bit)
==========================================

Folder Lookup shows how much space your folders use, so you can see where your disk space went.

OUR PROMISE: IT ONLY READS
--------------------------
Folder Lookup is read-only. It never deletes, moves, renames or changes your files or folders,
and it never opens or runs a file it scans. It only reads size, location and date information.

The only things it writes are:
  1. A CSV file, when you choose "Export", in a place you choose.
  2. Its own small settings and scan-history files in  %APPDATA%\FolderLookup\

HOW TO RUN (portable .zip)
--------------------------
  1. Unzip the whole folder anywhere you like (for example your Desktop or a USB stick).
     Do not run the program from inside the zip.
  2. Double-click  folder-lookup.exe .
  3. Pick a folder and start the scan.
Start it as a normal user. The program never asks for administrator rights by itself. Windows asks for
permission only if you press "Run as administrator", which can be offered when a drive does not report its
health to a normal user.
To remove it: close the program and delete the folder. To also remove its settings and history,
delete  %APPDATA%\FolderLookup\ .

HOW TO INSTALL (setup .exe, if you downloaded it)
-------------------------------------------------
The installer installs for your user only and needs no administrator rights.
It can be removed from  Settings > Apps > Installed apps . Uninstalling keeps your settings and
history in  %APPDATA%\FolderLookup\  (delete that folder yourself if you want them gone).

WINDOWS SMARTSCREEN WARNING
---------------------------
This program and its installer are not code-signed, so Windows SmartScreen may say
"Windows protected your PC" or "Unknown publisher" the first time you run it.
If you got the file from a source you trust, choose "More info" and then "Run anyway".
You can check that your download is intact: compare its SHA-256 checksum with the one in SHA256SUMS.txt
(PowerShell:  Get-FileHash <file> -Algorithm SHA256 ).

THIRD-PARTY SOFTWARE
--------------------
THIRD-PARTY-LICENSES.txt lists the open-source libraries built into this program and their licences, and
it holds the licence texts that come with those libraries (the copyright notices that the MIT, BSD, ISC and
Apache licences ask to be passed on with copies of the program).
"@
    Set-Content -LiteralPath (Join-Path $stage 'README.txt') -Value ($readmeText -replace "`r?`n", "`r`n") -Encoding UTF8

    # Licence listing: every library the program is built from, with the licence it declares (cargo tree).
    $licenceLines = @()
    $licenceStatus = 'listing generated'
    try {
        $treeOut = @(& cmd.exe /c 'cargo tree -e normal --prefix none -f "{p}|{l}" 2>nul')
        if ($LASTEXITCODE -ne 0 -or $treeOut.Count -eq 0) { throw 'cargo tree failed' }
        $licenceLines = $treeOut |
            ForEach-Object { ($_ -replace '\s*\(\*\)\s*$', '').Trim() } |
            Where-Object { $_ -and $_ -notmatch '^folder-lookup ' } |
            Sort-Object -Unique
    } catch {
        $licenceStatus = 'listing could not be generated'
        Write-Host "WARNING: could not list dependency licences: $($_.Exception.Message)" -ForegroundColor Yellow
    }
    $licenceTexts = if ($licenceLines.Count -gt 0) { Get-LicenceTexts $licenceLines } else { @{ Text = ''; Included = 0; Missing = @() } }
    $licenceHeader = @"
Folder Lookup $Version - third-party libraries
==============================================
These Rust libraries are built into folder-lookup.exe. PART 1 lists them: name version | licence declared in
the library's own Cargo.toml (SPDX expression; where it says "A OR B" the program may use either one; this
program uses Apache-2.0 where a library offers "Apache-2.0 OR GPL-2.0-only"). Libraries marked "(path)" are local.
PART 2 holds the licence and notice files that come with the libraries, copied from their source packages. A text
that several libraries share is printed once, with the names of the libraries it applies to.
Generated with: cargo tree -e normal

PART 1 - LIBRARIES AND DECLARED LICENCES
----------------------------------------
"@
    $licenceBody = if ($licenceLines.Count -gt 0) { ($licenceLines | ForEach-Object { $_ -replace '\|', '  |  ' }) -join "`r`n" } else { '(listing unavailable)' }
    $licenceMissing = ''
    if ($licenceTexts.Missing.Count -gt 0) {
        $licenceMissing = "`r`nNo licence file was found in the source package of these libraries, so only the declared licence above applies to them:`r`n  " + ($licenceTexts.Missing -join "`r`n  ") + "`r`n"
    }
    $licencePart2 = "`r`n`r`nPART 2 - LICENCE TEXTS`r`n----------------------`r`n" + ($licenceTexts.Text -replace "`r?`n", "`r`n") + $licenceMissing
    if ($licenceLines.Count -eq 0 -or $licenceTexts.Included -eq 0) {
        $licencePart2 = "`r`n`r`nPART 2 - LICENCE TEXTS`r`n----------------------`r`nThe licence texts could NOT be collected in this build (the Cargo registry sources were not found), so this file lists the licence names only.`r`n"
    }
    Set-Content -LiteralPath (Join-Path $stage 'THIRD-PARTY-LICENSES.txt') -Value (($licenceHeader -replace "`r?`n", "`r`n") + $licenceBody + $licencePart2) -Encoding UTF8
    Write-Host "Licence listing: $($licenceLines.Count) libraries ($licenceStatus)"
    if ($licenceTexts.Included -gt 0) {
        Write-Host "Licence texts: included for $($licenceTexts.Included) libraries; $($licenceTexts.Missing.Count) had no licence file in their package."
        if ($licenceTexts.Missing.Count -gt 0) { Write-Host "  Without a licence file: $($licenceTexts.Missing -join ', ')" -ForegroundColor Yellow }
    } else {
        Write-Host 'WARNING: licence texts were NOT included (only the licence names). The package is not ready to ship until they are.' -ForegroundColor Yellow
    }

    # I8: shipping without every licence text must be a conscious choice. Stop here, before anything is
    # written to dist\ besides the staging folder, and say which libraries lack a text.
    $licenceProblem = $null
    if ($licenceLines.Count -eq 0) { $licenceProblem = 'the library list could not be generated, so no licence text was collected' }
    elseif ($licenceTexts.Included -eq 0) { $licenceProblem = 'no licence text could be collected (Cargo registry sources not found; run cargo fetch or cargo build first)' }
    elseif ($licenceTexts.Missing.Count -gt 0) { $licenceProblem = "$($licenceTexts.Missing.Count) libraries have no licence text in the package" }
    if ($licenceProblem) {
        Write-Host ""
        Write-Host "LICENCE TEXTS MISSING: $licenceProblem." -ForegroundColor Red
        foreach ($name in $licenceTexts.Missing) { Write-Host "  - $name" -ForegroundColor Red }
        if (-not $AllowMissingLicences) {
            Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
            Stop-Packaging 'licence texts are missing (list above). Add them, or run again with -AllowMissingLicences to ship without them on purpose. No zip or installer was written.'
        }
        Write-Host 'WARNING: -AllowMissingLicences given. Shipping without the texts listed above. Do not ship this build unless that is intended.' -ForegroundColor Yellow
    }

    # The installer picks these up from dist\ too.
    Copy-Item -LiteralPath $ExePath -Destination (Join-Path $stage $ExeName)

    if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $topFolder = "FolderLookup-$Version"
    $zip = [System.IO.Compression.ZipFile]::Open($zipPath, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in @($ExeName, 'README.txt', 'THIRD-PARTY-LICENSES.txt')) {
            # Forward slashes in entry names, as the zip format requires (Compress-Archive in PowerShell 5.1 gets this wrong).
            [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, (Join-Path $stage $name), "$topFolder/$name", [System.IO.Compression.CompressionLevel]::Optimal)
        }
    } finally { $zip.Dispose() }
    Write-Host "Created $zipPath"

    # ---- 4. Installer -----------------------------------------------------------------------------------------
    Write-Step 'Windows installer (Inno Setup)'
    $installerBuilt = $false
    $installerNote = ''
    if ($SkipInstaller) {
        $installerNote = 'Skipped: -SkipInstaller was given.'
        Write-Host $installerNote -ForegroundColor Yellow
    } else {
        $iscc = $null
        if ($IsccPath) {
            if (Test-Path -LiteralPath $IsccPath) { $iscc = (Resolve-Path -LiteralPath $IsccPath).Path }
            else { Stop-Packaging "-IsccPath '$IsccPath' does not exist." }
        } else {
            $cmd = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
            if ($cmd) { $iscc = $cmd.Source }
            if (-not $iscc) {
                $candidates = @(
                    (Join-Path ${env:LOCALAPPDATA} 'Programs\Inno Setup 6\ISCC.exe'),
                    (Join-Path ${env:ProgramFiles} 'Inno Setup 6\ISCC.exe'),
                    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe')
                ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) }
                if ($candidates) { $iscc = @($candidates)[0] }
            }
        }
        if (-not $iscc) {
            $installerNote = 'Skipped: Inno Setup 6 (ISCC.exe) was not found on PATH or in its usual folders. ' +
                'Install Inno Setup 6, or pass -IsccPath <full path to ISCC.exe>, to build the installer. Nothing was installed by this script.'
            Write-Host "INSTALLER NOT BUILT. $installerNote" -ForegroundColor Yellow
        } else {
            Write-Host "Using $iscc"
            if (Test-Path -LiteralPath $setupPath) { Remove-Item -LiteralPath $setupPath -Force }
            $iss = Join-Path $ScriptDir 'installer.iss'
            $isccArgs = @(
                "/DAppVersion=$Version",
                "/DSourceDir=$stage",
                "/DOutputDir=$DistDir",
                "/DOutputBaseName=FolderLookup-$Version-x64-setup",
                '/Q',
                $iss
            )
            & $iscc @isccArgs
            if ($LASTEXITCODE -ne 0) { Stop-Packaging "ISCC.exe failed (exit code $LASTEXITCODE)." }
            if (-not (Test-Path -LiteralPath $setupPath)) { Stop-Packaging "ISCC.exe finished but $setupPath is missing." }
            $installerBuilt = $true
            Write-Host "Created $setupPath"
        }
    }

    # A setup .exe left from an earlier run no longer matches this build: remove it, so dist\ holds only this run.
    if (-not $installerBuilt -and (Test-Path -LiteralPath $setupPath)) {
        Remove-Item -LiteralPath $setupPath -Force
        Write-Host "Removed the old $setupName from an earlier run (it does not match this build)."
    }

    # ---- 5. Checksums -----------------------------------------------------------------------------------------
    Write-Step 'Checksums'
    $outputs = @($zipPath)
    if ($installerBuilt) { $outputs += $setupPath }
    $sumLines = @()
    foreach ($f in $outputs) {
        $hash = (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash.ToLowerInvariant()
        $sumLines += "$hash  $(Split-Path -Leaf $f)"
        $size = (Get-Item -LiteralPath $f).Length
        Write-Host ("{0}`n    size:   {1:N0} bytes ({2:N2} MB)`n    SHA256: {3}" -f $f, $size, ($size / 1MB), $hash)
    }
    Set-Content -LiteralPath (Join-Path $DistDir 'SHA256SUMS.txt') -Value $sumLines -Encoding ASCII
    # Checksum file lines are "<hash>  <file>"; it holds only the files built in this run.
    Write-Host "Checksums written to $(Join-Path $DistDir 'SHA256SUMS.txt')"

    Remove-Item -LiteralPath $stage -Recurse -Force

    Write-Step 'Done'
    Write-Host "Version $Version packaged."
    if (-not $installerBuilt) { Write-Host "Installer: NOT built. $installerNote" -ForegroundColor Yellow }
    if ($SkipChecks) { Write-Host 'Reminder: the quality gates were skipped in this run.' -ForegroundColor Yellow }
    if ($licenceProblem) { Write-Host "Reminder: this package ships with missing licence texts ($licenceProblem)." -ForegroundColor Yellow }
}
finally {
    Pop-Location
}
