<#
.SYNOPSIS
  Creates a test tree for Folder Lookup scans (performance, memory and edge cases), or removes one.

.EXAMPLE
  .\make-test-tree.ps1 -Root D:\TestTree -FileCount 2000
  .\make-test-tree.ps1 -Root D:\TestTree -FileCount 1000000
  .\make-test-tree.ps1 -Root D:\TestTree -Cleanup

.NOTES
  - Writes only below -Root. -Root must not exist yet or must be empty.
  - -Root must not be inside this repository.
  - Writes expected.json in the root: counts, logical sizes and estimated allocated sizes, in total and per
    folder, so a mismatch can be traced to one folder. See the "notes" array in that file.
  - Tree layout:
      bulk\                  -FileCount files (0 to 49 KB), nested folders. No links of any kind.
      edge\unicode           names with accented, CJK and symbol characters
      edge\longname          one name of 255 characters
      edge\longpath          a path over 300 characters
      edge\loop              junction loop: loop\a\back -> loop
      edge\symlinks          one directory symlink and one file symlink (needs symlink permission)
      edge\hardlink          two names for one 16 KB file
      edge\empty             empty folder
      edge\many              -ManyCount empty files in ONE folder (default 100,000)
      edge\noaccess          folder the current user is denied (best effort)
      FakeWindows\, FakeOneDrive\   plain folders for the skip-rule tests
  - -Cleanup resets the ACL of noaccess, removes the junction and symlinks first, then deletes the whole
    tree. It only works on a folder that holds an expected.json written by this script.
  - Windows PowerShell 5.1 or later.
#>
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [int]$FilesPerFolder = 200,
    [int]$FileCount = 2000,
    [int]$ManyCount = 100000,
    [int]$ClusterSize = 0,
    [switch]$Cleanup
)

$ErrorActionPreference = 'Stop'

# --- safety checks -----------------------------------------------------------
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path.TrimEnd('\')
$rootFull = [IO.Path]::GetFullPath($Root).TrimEnd('\')
if ($rootFull -eq $repo -or $rootFull.StartsWith($repo + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw "Root must be outside the repository ($repo)."
}
if ([IO.Path]::GetPathRoot($rootFull).TrimEnd('\') -eq $rootFull) {
    throw "Root must be a folder, not a drive root."
}

function Ext([string]$p) { if ($p.StartsWith('\\?\')) { $p } else { '\\?\' + $p } }

# --- cleanup mode ----------------------------------------------------------------
if ($Cleanup) {
    $marker = Join-Path $rootFull 'expected.json'
    if (-not (Test-Path -LiteralPath $marker)) { throw "No expected.json in $rootFull; refusing to delete a folder this script did not make." }
    $meta = Get-Content -LiteralPath $marker -Raw | ConvertFrom-Json
    if ($meta.generator -ne 'make-test-tree.ps1') { throw "expected.json was not written by make-test-tree.ps1; refusing." }
    $noAccessPath = Join-Path $rootFull 'edge\noaccess'
    if (Test-Path -LiteralPath $noAccessPath) { & icacls.exe $noAccessPath /reset | Out-Null }
    # remove links first so nothing is followed
    $junctionPath = Join-Path $rootFull 'edge\loop\a\back'
    if (Test-Path -LiteralPath $junctionPath) { & cmd.exe /c rmdir "$junctionPath" | Out-Null }
    $dirLink = Join-Path $rootFull 'edge\symlinks\dirlink'
    if (Test-Path -LiteralPath $dirLink) { & cmd.exe /c rmdir "$dirLink" | Out-Null }
    $fileLink = Join-Path $rootFull 'edge\symlinks\filelink'
    if (Test-Path -LiteralPath $fileLink) { & cmd.exe /c del /f /q "$fileLink" | Out-Null }
    [IO.Directory]::Delete((Ext $rootFull), $true)
    Write-Host "Removed $rootFull"
    return
}

if ((Test-Path -LiteralPath $rootFull) -and (Get-ChildItem -LiteralPath $rootFull -Force | Select-Object -First 1)) {
    throw "Root exists and is not empty: $rootFull"
}
if ($FileCount -lt 1 -or $FilesPerFolder -lt 1 -or $ManyCount -lt 1) { throw "FileCount, FilesPerFolder and ManyCount must be at least 1." }

# --- cluster size (for the allocated-size estimate) -------------------------------
function Get-ClusterSizeOf([string]$path) {
    try {
        if (-not ('FolderLookupTest.Native' -as [type])) {
            Add-Type -Namespace FolderLookupTest -Name Native -ErrorAction Stop -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode, SetLastError = true)]
public static extern bool GetDiskFreeSpaceW(string root, out uint sectorsPerCluster, out uint bytesPerSector, out uint freeClusters, out uint totalClusters);
'@
        }
        [uint32]$spc = 0; [uint32]$bps = 0; [uint32]$fc = 0; [uint32]$tc = 0
        if ([FolderLookupTest.Native]::GetDiskFreeSpaceW([IO.Path]::GetPathRoot($path), [ref]$spc, [ref]$bps, [ref]$fc, [ref]$tc)) {
            return [long]($spc * $bps)
        }
    } catch { }
    return 0
}
$clusterSource = 'parameter'
if ($ClusterSize -le 0) {
    $ClusterSize = [int](Get-ClusterSizeOf $rootFull)
    $clusterSource = 'GetDiskFreeSpaceW'
    if ($ClusterSize -le 0) { $ClusterSize = 4096; $clusterSource = 'default 4096' }
}

# --- bookkeeping -------------------------------------------------------------------
$zero = New-Object byte[] (64KB)
# per-folder statistics, keyed by 'bulk', 'edge\unicode', 'FakeWindows', ...
$stats = @{}
function Get-Stat([string]$key) {
    if (-not $script:stats.ContainsKey($key)) {
        $script:stats[$key] = @{ folders = 0; files = 0; bytes = [long]0; allocated = [long]0; links = 0; extraNames = 0 }
    }
    $script:stats[$key]
}
function Get-Alloc([long]$size) {
    if ($size -le 0) { return [long]0 }
    [long]([Math]::Ceiling($size / [double]$script:ClusterSize) * $script:ClusterSize)
}

# Creates the folder and any missing parents, counting each new folder under $key.
function New-TestDir([string]$path, [string]$key) {
    $st = Get-Stat $key
    $p = $path
    while (-not [IO.Directory]::Exists((Ext $p))) {
        $st.folders++
        $p = [IO.Path]::GetDirectoryName($p)
    }
    [void][IO.Directory]::CreateDirectory((Ext $path))
}

function New-TestFile([string]$path, [long]$size, [string]$key) {
    $fs = [IO.File]::Create((Ext $path))
    try {
        $left = $size
        while ($left -gt 0) {
            $n = [int][Math]::Min($left, $zero.Length)
            $fs.Write($zero, 0, $n)
            $left -= $n
        }
    } finally { $fs.Dispose() }
    $st = Get-Stat $key
    $st.files++
    $st.bytes += $size
    $st.allocated += (Get-Alloc $size)
}

[void][IO.Directory]::CreateDirectory((Ext $rootFull))
$edge = Join-Path $rootFull 'edge'
New-TestDir $edge 'edge'

# --- 1. bulk tree: nested folders, files of known sizes, no links of any kind --------
$bulk = Join-Path $rootFull 'bulk'
New-TestDir $bulk 'bulk'
$made = 0
$folderIndex = 0
while ($made -lt $FileCount) {
    $a = $folderIndex % 20
    $b = [int][Math]::Floor($folderIndex / 20) % 50
    $c = [int][Math]::Floor($folderIndex / 1000)
    $dir = Join-Path $bulk ("d{0:D2}\e{1:D2}\f{2:D4}" -f $a, $b, $c)
    New-TestDir $dir 'bulk'
    $inFolder = [Math]::Min($FilesPerFolder, $FileCount - $made)
    for ($i = 0; $i -lt $inFolder; $i++) {
        $size = (($made + $i) % 50) * 1KB          # 0 to 49 KB, repeating
        New-TestFile (Join-Path $dir ("file{0:D7}.dat" -f ($made + $i))) $size 'bulk'
    }
    $made += $inFolder
    $folderIndex++
    if (($folderIndex % 100) -eq 0) { Write-Host ("bulk: {0} / {1} files" -f $made, $FileCount) }
}

# --- 2. edge cases -------------------------------------------------------------
# Unicode names
$uni = Join-Path $edge 'unicode'
New-TestDir $uni 'edge\unicode'
foreach ($n in @('caf' + [char]0x00E9 + '.txt', ([string][char]0x65E5 + [char]0x672C + [char]0x8A9E + '.txt'), ('r' + [char]0x00E9 + 'sum' + [char]0x00E9 + ' ' + [char]0x2603 + '.txt'))) {
    New-TestFile (Join-Path $uni $n) 1KB 'edge\unicode'
}

# Very long name (255 characters, the file system limit for one name)
$longDir = Join-Path $edge 'longname'
New-TestDir $longDir 'edge\longname'
New-TestFile (Join-Path $longDir (('n' * 251) + '.txt')) 2KB 'edge\longname'

# Path over 260 characters
$deep = Join-Path $edge 'longpath'
while ($deep.Length -lt 300) { $deep = Join-Path $deep ('segment_' + ('x' * 20)) }
New-TestDir $deep 'edge\longpath'
New-TestFile (Join-Path $deep 'deep.dat') 4KB 'edge\longpath'

# Junction loop: loop\a\back -> loop (a scanner that follows links never ends)
$loop = Join-Path $edge 'loop'
$loopA = Join-Path $loop 'a'
New-TestDir $loopA 'edge\loop'
New-TestFile (Join-Path $loopA 'inside.dat') 8KB 'edge\loop'
$junction = $null
try {
    $junction = New-Item -ItemType Junction -Path (Join-Path $loopA 'back') -Target $loop
    (Get-Stat 'edge\loop').links++
} catch { Write-Warning "Could not create the junction loop: $($_.Exception.Message)" }

# Symbolic links: one to a directory, one to a file. Need symlink permission (developer mode or administrator).
$sym = Join-Path $edge 'symlinks'
New-TestDir (Join-Path $sym 'real') 'edge\symlinks'
New-TestFile (Join-Path $sym 'real\file.dat') 3KB 'edge\symlinks'
$dirSymlinkMade = $false
$fileSymlinkMade = $false
try {
    New-Item -ItemType SymbolicLink -Path (Join-Path $sym 'dirlink') -Target (Join-Path $sym 'real') | Out-Null
    $dirSymlinkMade = $true; (Get-Stat 'edge\symlinks').links++
    New-Item -ItemType SymbolicLink -Path (Join-Path $sym 'filelink') -Target (Join-Path $sym 'real\file.dat') | Out-Null
    $fileSymlinkMade = $true; (Get-Stat 'edge\symlinks').links++
} catch { Write-Warning "Could not create all symbolic links (needs developer mode or administrator): $($_.Exception.Message)" }

# Hard link: two names, one file (counted once)
$hl = Join-Path $edge 'hardlink'
New-TestDir $hl 'edge\hardlink'
$hlFile = Join-Path $hl 'original.dat'
New-TestFile $hlFile 16KB 'edge\hardlink'
$hardLinkMade = $false
try {
    New-Item -ItemType HardLink -Path (Join-Path $hl 'linked.dat') -Target $hlFile | Out-Null
    $hardLinkMade = $true
    (Get-Stat 'edge\hardlink').extraNames++
} catch { Write-Warning "Could not create the hard link: $($_.Exception.Message)" }

# Empty folder
New-TestDir (Join-Path $edge 'empty') 'edge\empty'

# One folder with many files (default 100,000, the figure in plan\specs.md)
$many = Join-Path $edge 'many'
New-TestDir $many 'edge\many'
for ($i = 0; $i -lt $ManyCount; $i++) {
    New-TestFile (Join-Path $many ("m{0:D6}.dat" -f $i)) 0 'edge\many'
    if ((($i + 1) % 20000) -eq 0) { Write-Host ("many: {0} / {1} files" -f ($i + 1), $ManyCount) }
}

# Fake system and cloud folders (plain folders for the skip-rule tests that point the system root and
# cloud roots at them; the app itself always fills those from Windows)
$fakeWin = Join-Path $rootFull 'FakeWindows'
New-TestDir (Join-Path $fakeWin 'WinSxS') 'FakeWindows'
New-TestFile (Join-Path $fakeWin 'system.dat') 32KB 'FakeWindows'
New-TestFile (Join-Path $fakeWin 'WinSxS\component.dat') 32KB 'FakeWindows'
$fakeCloud = Join-Path $rootFull 'FakeOneDrive'
New-TestDir $fakeCloud 'FakeOneDrive'
New-TestFile (Join-Path $fakeCloud 'placeholder.dat') 5KB 'FakeOneDrive'

# Folder without access for the current user (best effort; needs permission to change ACLs on the folder).
# Done last so this script never has to read it back.
$noAccess = Join-Path $edge 'noaccess'
New-TestDir $noAccess 'edge\noaccess'
New-TestFile (Join-Path $noAccess 'secret.dat') 1KB 'edge\noaccess'
$noAccessMade = $false
try {
    $acl = Get-Acl -LiteralPath $noAccess
    $rule = New-Object Security.AccessControl.FileSystemAccessRule([Security.Principal.WindowsIdentity]::GetCurrent().Name, 'ListDirectory,ReadData', 'Deny')
    $acl.AddAccessRule($rule)
    Set-Acl -LiteralPath $noAccess -AclObject $acl
    $noAccessMade = $true
} catch { Write-Warning "Could not deny access on noaccess\: $($_.Exception.Message)" }

# --- 3. expected.json ----------------------------------------------------------
function Sum-Stats($items) {
    $t = [ordered]@{ folders = 0; files = 0; bytes = [long]0; allocatedBytesEstimate = [long]0; links = 0; extraHardLinkNames = 0 }
    foreach ($s in $items) {
        $t.folders += $s.folders; $t.files += $s.files; $t.bytes += $s.bytes
        $t.allocatedBytesEstimate += $s.allocated; $t.links += $s.links; $t.extraHardLinkNames += $s.extraNames
    }
    $t
}
function Convert-Stat($s) {
    [ordered]@{ folders = $s.folders; files = $s.files; bytes = $s.bytes; allocatedBytesEstimate = $s.allocated; links = $s.links; extraHardLinkNames = $s.extraNames }
}

$perFolder = [ordered]@{}
foreach ($k in ($stats.Keys | Sort-Object)) { $perFolder[$k] = Convert-Stat $stats[$k] }
$topLevel = [ordered]@{}
foreach ($g in ($stats.Keys | Group-Object { ($_ -split '\\')[0] } | Sort-Object Name)) {
    $topLevel[$g.Name] = Sum-Stats ($g.Group | ForEach-Object { $stats[$_] })
}
$total = Sum-Stats $stats.Values

# What a scan of -Root should show when the noaccess folder cannot be listed: the folder itself still counts
# as a folder, its one file does not.
$na = $stats['edge\noaccess']
$denied = [ordered]@{
    folders                = $total.folders
    files                  = $total.files - $(if ($noAccessMade) { $na.files } else { 0 })
    bytes                  = $total.bytes - $(if ($noAccessMade) { $na.bytes } else { 0 })
    allocatedBytesEstimate = $total.allocatedBytesEstimate - $(if ($noAccessMade) { $na.allocated } else { 0 })
}

$notes = @(
    'Logical sizes (bytes) are exact: bulk files are (index mod 50) KB; other sizes are listed in the script.',
    'allocatedBytesEstimate rounds each file up to clusterSize; empty files count 0. It is an estimate: real NTFS allocation can differ (small resident files, compression, sparse files). Compare logical sizes exactly and allocated sizes with tolerance.',
    'folders does not include the root folder itself. files counts regular files only, each hard-linked file once; extraHardLinkNames is the number of additional names for those files. A scan that lists every name sees files + extraHardLinkNames file entries but must add the size once.',
    'links (junction and symbolic links) are listed by a scan as items of size 0 and are not followed; they are in neither folders nor files nor bytes.',
    'expected.json is itself a file in the root, so a scan of the root finds one file more than counts.files and expectedJsonBytes more than counts.bytes (also in whenNoAccessDenied). Per-folder entries are not affected.',
    'edge\noaccess\secret.dat (1 KB) cannot be read when features.noAccessFolderDenied is true; use scanWhenNoAccessDenied for that case.',
    'No hard links or links of any kind exist below bulk\, FakeWindows\ and FakeOneDrive\, so those totals match Explorer Properties (apart from allocation rounding). Explorer counts hard-linked files once per name, so do not compare edge\hardlink with it.',
    'FakeOneDrive\placeholder.dat is an ordinary file without cloud attributes. The placeholder rule needs a core test with supplied attributes, and a manual check in a real OneDrive folder if available.'
)

function Write-Expected([long]$jsonBytes) {
    $expected = [ordered]@{
        generator            = 'make-test-tree.ps1'
        schema               = 2
        root                 = $rootFull
        createdAt            = (Get-Date).ToString('s')
        parameters           = [ordered]@{ fileCount = $FileCount; filesPerFolder = $FilesPerFolder; manyCount = $ManyCount }
        clusterSize          = $ClusterSize
        clusterSizeSource    = $clusterSource
        features             = [ordered]@{
            junctionLoopCreated   = [bool]$junction
            directorySymlinkCreated = $dirSymlinkMade
            fileSymlinkCreated    = $fileSymlinkMade
            hardLinkCreated       = $hardLinkMade
            noAccessFolderDenied  = $noAccessMade
        }
        expectedJsonBytes    = $jsonBytes
        counts               = $total
        scanWhenNoAccessDenied = $denied
        topLevel             = $topLevel
        perFolder            = $perFolder
        notes                = $notes
    }
    $expected | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $rootFull 'expected.json') -Encoding UTF8
}
# expected.json contains its own size, so write until the number settles
$jsonPath = Join-Path $rootFull 'expected.json'
$size = 0
for ($pass = 0; $pass -lt 4; $pass++) {
    Write-Expected $size
    $newSize = (Get-Item -LiteralPath $jsonPath).Length
    if ($newSize -eq $size) { break }
    $size = $newSize
}

Write-Host ("Done. {0} folders, {1} files, {2} bytes under {3}" -f $total.folders, $total.files, $total.bytes, $rootFull)
Write-Host "To remove: .\make-test-tree.ps1 -Root `"$rootFull`" -Cleanup"
