<#
.SYNOPSIS
  Build Dictate from this checkout and install or upgrade it (Windows).

.DESCRIPTION
  Your library is never touched. Recordings, transcripts, notes, models and
  settings live in %APPDATA%\dev.dictate.app, not in the app. Installing a new
  build replaces only the app. Before it does, this script copies the database
  and key file into that folder's backups\pre-upgrade-<old>-to-<new>-<time>\
  folder, and the new version upgrades the database in place the first time it
  opens it.

  Needs: Rust (rustup), Node 22+, CMake, Git, and the Visual Studio Build Tools
  with "Desktop development with C++".

.PARAMETER NoPull
  Build the checkout as it is (default: git pull --ff-only).

.PARAMETER BuildOnly
  Build the installer but do not install it.

.PARAMETER AllowDowngrade
  Install even if the installed version is newer.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\upgrade.ps1
#>
[CmdletBinding()]
param(
  [switch]$NoPull,
  [switch]$BuildOnly,
  [switch]$AllowDowngrade
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Identifier = 'dev.dictate.app'
$DataDir = Join-Path $env:APPDATA $Identifier
$Processes = @('dictate-app', 'dictate-worker', 'dictate-llm-host')

function Say([string]$m) { Write-Host "`n==> $m" -ForegroundColor Cyan }
function Warn([string]$m) { Write-Warning $m }
function Die([string]$m) { Write-Host "error: $m" -ForegroundColor Red; exit 1 }
function Have([string]$c) { [bool](Get-Command $c -ErrorAction SilentlyContinue) }

# Run a native command and stop if it fails.
function Invoke-Native {
  param([string]$Exe, [string[]]$Arguments)
  & $Exe @Arguments
  if ($LASTEXITCODE -ne 0) { Die "$Exe $($Arguments -join ' ') failed (exit $LASTEXITCODE)" }
}

function Get-Running {
  @(Get-Process -Name $Processes -ErrorAction SilentlyContinue | Select-Object -ExpandProperty ProcessName -Unique)
}

function ConvertTo-Version([string]$v) {
  $core = ($v -split '[-+~]')[0]
  $parts = @($core -split '\.' | ForEach-Object { [int]($_ -replace '\D', '0') })
  while ($parts.Count -lt 3) { $parts += 0 }
  [version]::new($parts[0], $parts[1], $parts[2])
}

# ---- 1. Prerequisites -------------------------------------------------------
Say 'Checking build tools'
$missing = @('git', 'cargo', 'rustup', 'node', 'npm', 'cmake') | Where-Object { -not (Have $_) }
if ($missing) {
  Write-Host "Missing: $($missing -join ', ')"
  Write-Host '  Rust: https://rustup.rs   Node 22+: https://nodejs.org   CMake: https://cmake.org/download'
  Write-Host '  C++ compiler: Visual Studio Build Tools, workload "Desktop development with C++"'
  exit 1
}
$nodeMajor = [int](& node -p 'process.versions.node.split(".")[0]')
if ($nodeMajor -lt 22) { Die "Node 22 or newer is needed (found $(& node -v))" }

# ---- 2. Dictate must not be running ----------------------------------------
$running = @(Get-Running)
if ($running.Count -gt 0 -and -not $BuildOnly) {
  Die "Dictate is running ($($running -join ', ')). Quit it (and let any recording finish) first, then run this again."
}

# ---- 3. Update the source ---------------------------------------------------
Set-Location $Root
if (-not $NoPull) {
  $dirty = & git status --porcelain --untracked-files=no
  & git rev-parse --abbrev-ref --symbolic-full-name '@{u}' *> $null
  $hasUpstream = ($LASTEXITCODE -eq 0)
  if ($dirty) {
    Warn 'The checkout has local changes; building it as it is (no git pull).'
  } elseif ($hasUpstream) {
    Say 'Updating the source (git pull --ff-only)'
    & git pull --ff-only
    if ($LASTEXITCODE -ne 0) { Die 'git pull failed; fix the checkout or run with -NoPull' }
  } else {
    Warn 'This branch has no upstream; building it as it is.'
  }
}

$NewVersion = (Get-Content (Join-Path $Root 'app\src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json).version

# ---- 4. Installed version ---------------------------------------------------
$OldVersion = $null
$uninstallKeys = @(
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
$entry = Get-ItemProperty $uninstallKeys -ErrorAction SilentlyContinue |
  Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'Dictate' } |
  Select-Object -First 1
if ($entry -and $entry.PSObject.Properties['DisplayVersion']) { $OldVersion = $entry.DisplayVersion }

if ($OldVersion) {
  Write-Host "Installed: Dictate $OldVersion   This checkout: Dictate $NewVersion"
  if ((ConvertTo-Version $OldVersion) -gt (ConvertTo-Version $NewVersion) -and -not $AllowDowngrade -and -not $BuildOnly) {
    Die 'The installed version is newer. Its library may use a database layout this older build cannot read. Run with -AllowDowngrade only if you are sure.'
  }
} else {
  Write-Host "No installed Dictate found; this checkout is Dictate $NewVersion."
}

# ---- 5. Build -----------------------------------------------------------------
Say 'Installing frontend dependencies'
Push-Location (Join-Path $Root 'app')
try { Invoke-Native npm @('ci', '--no-audit', '--no-fund') } finally { Pop-Location }

Say 'Building the worker and the notes model host (this takes a while the first time)'
Invoke-Native node @('scripts/build-sidecars.mjs', '--profile', 'release')

# Local builds have no updater signing key, so skip the updater artifacts.
$localConf = Join-Path ([IO.Path]::GetTempPath()) ("dictate-local-conf-{0}.json" -f [guid]::NewGuid())
Set-Content -Path $localConf -Value '{ "bundle": { "createUpdaterArtifacts": false } }' -Encoding ascii

Say 'Building the app'
Push-Location (Join-Path $Root 'app')
try {
  Invoke-Native npx @('tauri', 'build', '--bundles', 'nsis',
    '--config', 'src-tauri/tauri.release.conf.json', '--config', $localConf)
} finally {
  Pop-Location
  Remove-Item $localConf -ErrorAction SilentlyContinue
}

$bundleDir = Join-Path $Root 'target\release\bundle\nsis'
$installer = Get-ChildItem -Path $bundleDir -Filter "Dictate_$($NewVersion)_*-setup.exe" -ErrorAction SilentlyContinue |
  Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $installer) {
  $installer = Get-ChildItem -Path $bundleDir -Filter '*-setup.exe' -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
}
if (-not $installer) { Die "The build finished but no installer was found in $bundleDir" }
Write-Host "Built: $($installer.FullName)"

if ($BuildOnly) {
  Say 'Done (build only). Nothing was installed.'
  exit 0
}

# Check again: the build takes long enough for someone to open the app.
if (@(Get-Running).Count -gt 0) {
  Die 'Dictate was opened during the build. Quit it and run this again (add -NoPull; the build is cached).'
}

# ---- 6. Back up the library database and key ---------------------------------
$backup = $null
if (Test-Path $DataDir) {
  Say 'Backing up your library database'
  $from = if ($OldVersion) { $OldVersion } else { 'unknown' }
  $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
  $backup = Join-Path $DataDir "backups\pre-upgrade-$from-to-$NewVersion-$stamp"
  # Top-level files only: the database (with its -wal/-shm journal), the
  # wrapped key and small state files. Audio and models are not copied:
  # nothing in an upgrade writes to them.
  $files = @(Get-ChildItem -Path $DataDir -File)
  if ($files.Count -eq 0) {
    $backup = $null
    Write-Host 'Nothing to back up yet.'
  } else {
    New-Item -ItemType Directory -Path $backup -Force | Out-Null
    foreach ($f in $files) {
      $dest = Join-Path $backup $f.Name
      Copy-Item -LiteralPath $f.FullName -Destination $dest
      if ((Get-FileHash -LiteralPath $f.FullName).Hash -ne (Get-FileHash -LiteralPath $dest).Hash) {
        Die "Backup of $($f.Name) did not verify; nothing was installed."
      }
    }
    Write-Host "Saved to: $backup"
  }
}

# ---- 7. Install ------------------------------------------------------------------
Say "Installing Dictate $NewVersion"
# The installer upgrades in place: it replaces the program files and leaves
# %APPDATA%\dev.dictate.app alone.
$p = Start-Process -FilePath $installer.FullName -ArgumentList '/S' -Wait -PassThru
if ($p.ExitCode -ne 0) { Die "The installer failed (exit $($p.ExitCode)). Your previous install and library are unchanged." }

Say "Dictate $NewVersion is installed"
Write-Host "Your library: $DataDir (unchanged)"
if ($backup) { Write-Host "Database backup: $backup" }
Write-Host 'The library is upgraded the first time the new version opens it.'
Write-Host 'Windows SmartScreen may warn about the first run of an unsigned local build; choose More info, then Run anyway.'
