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

  Once the installed app is checked, the build files and the dependencies the
  build downloaded into this checkout are deleted. If anything fails they
  stay, so a second try is quick. When there is nothing new, nothing happens.

  Needs: Rust (rustup), Node 22+, CMake, Git, and the Visual Studio Build Tools
  with "Desktop development with C++".

.PARAMETER NoPull
  Build the checkout as it is (default: git pull --ff-only).

.PARAMETER BuildOnly
  Build the installer but do not install it.

.PARAMETER Keep
  Keep the build files (the next upgrade is faster).

.PARAMETER Force
  Build and install even if this version is installed.

.PARAMETER AllowDowngrade
  Install even if the installed version is newer.

.PARAMETER Clean
  Delete this checkout's builds and downloaded dependencies (target\,
  node_modules\, sidecar builds, downloaded eval models), so the checkout is
  as freshly cloned. The installed app is kept.

.PARAMETER Uninstall
  -Clean, and uninstall the app, remove its caches and web view data, and the
  Rust toolchain this project pinned (if it is not your default). Your
  library is kept.

.PARAMETER DeleteLibrary
  With -Uninstall: also delete the library (every recording, transcript and
  note, its backups and its key in Windows Credential Manager). Always asks
  you to type DELETE. This cannot be undone.

.PARAMETER RemoveCheckout
  With -Uninstall: finally delete this source folder, this script included.

.PARAMETER Yes
  Do not ask before each removal (deleting the library still asks).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\upgrade.ps1

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\upgrade.ps1 -Uninstall
#>
[CmdletBinding()]
param(
  [switch]$NoPull,
  [switch]$BuildOnly,
  [switch]$Keep,
  [switch]$Force,
  [switch]$AllowDowngrade,
  [switch]$Clean,
  [switch]$Uninstall,
  [switch]$DeleteLibrary,
  [switch]$RemoveCheckout,
  [switch]$Yes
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

# Run a native command whose stderr does not matter. Windows PowerShell 5.1
# turns redirected stderr into a terminating error under 'Stop', so relax it.
# Returns stdout lines; the exit code is in $LASTEXITCODE.
function Invoke-Quiet {
  param([string]$Exe, [string[]]$Arguments)
  if (-not (Have $Exe)) { $global:LASTEXITCODE = 127; return }
  $old = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try { & $Exe @Arguments 2>$null } finally { $ErrorActionPreference = $old }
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

# ---- Removal: -Clean and -Uninstall ------------------------------------------
function Confirm-Step([string]$q) {
  if ($Yes) { return $true }
  $a = Read-Host "$q [y/N]"
  return ($a -match '^(y|yes)$')
}

function Get-SizeText([string]$path) {
  [long]$bytes = 0
  $item = Get-Item -LiteralPath $path -Force
  if ($item.PSIsContainer) {
    Get-ChildItem -LiteralPath $path -Recurse -Force -File -ErrorAction SilentlyContinue |
      ForEach-Object { $bytes += $_.Length }
  } else {
    $bytes = $item.Length
  }
  if ($bytes -ge 1GB) { '{0:N1} GB' -f ($bytes / 1GB) } elseif ($bytes -ge 1MB) { '{0:N0} MB' -f ($bytes / 1MB) } else { '{0:N0} KB' -f ($bytes / 1KB) }
}

function Remove-Paths([string]$label, [string[]]$paths) {
  $existing = @($paths | Where-Object { $_ -and (Test-Path -LiteralPath $_) })
  if ($existing.Count -eq 0) { return }
  Write-Host "${label}:"
  foreach ($p in $existing) { Write-Host "  $p ($(Get-SizeText $p))" }
  if (Confirm-Step 'Remove these?') {
    foreach ($p in $existing) { Remove-Item -LiteralPath $p -Recurse -Force }
    Write-Host '  removed'
  } else {
    Write-Host '  kept'
  }
}

# What a build leaves in the checkout.
$BuildFiles = @('target', 'node_modules', 'app\node_modules', 'app\dist', 'app\.svelte-kit',
  'app\src-tauri\binaries', 'app\src-tauri\gen', 'sidecars\dictate-ane\.build',
  'sidecars\dictate-ane\.swiftpm', 'sidecars\dictate-ane\Package.resolved') |
  ForEach-Object { Join-Path $Root $_ }

function Invoke-CleanCheckout {
  Say 'Cleaning the checkout (builds and downloaded dependencies)'
  $models = @()
  $modelsDir = Join-Path $Root 'models'
  if (Test-Path $modelsDir) {
    $models = @(Get-ChildItem -LiteralPath $modelsDir -Directory | Where-Object Name -ne 'manifest' | ForEach-Object FullName)
  }
  Remove-Paths "Build output and dependencies in $Root" (@($BuildFiles) + $models)
  Remove-Paths 'Neural Engine check results' @((Join-Path $Root 'mac-check'))
  Invoke-Quiet git @('-C', $Root, 'checkout', '--', 'app/src-tauri/tauri.release.conf.json') | Out-Null
}

function Invoke-UninstallApp {
  if (@(Get-Running).Count -gt 0) { Die 'Dictate is running. Quit it first, then run this again.' }
  Say 'Removing the installed app'
  $keys = @(
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
  )
  $apps = @(Get-ItemProperty $keys -ErrorAction SilentlyContinue |
    Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'Dictate' })
  foreach ($a in $apps) {
    $cmd = if ($a.PSObject.Properties['QuietUninstallString'] -and $a.QuietUninstallString) { $a.QuietUninstallString } else { $a.UninstallString }
    if (-not $cmd) { continue }
    if (-not (Confirm-Step "Uninstall Dictate $($a.DisplayVersion)?")) { Write-Host '  kept'; continue }
    if ($cmd -match '(?i)msiexec') {
      $code = ([regex]::Match($cmd, '\{[0-9A-Fa-f-]+\}')).Value
      $p = Start-Process msiexec.exe -ArgumentList "/x $code /passive" -Wait -PassThru
    } else {
      $exe = ([regex]::Match($cmd, '^\s*"([^"]+)"|^\s*(\S+)'))
      $path = if ($exe.Groups[1].Success) { $exe.Groups[1].Value } else { $exe.Groups[2].Value }
      # The NSIS uninstaller keeps %APPDATA%\dev.dictate.app unless told otherwise.
      $p = Start-Process -FilePath $path -ArgumentList '/S' -Wait -PassThru
    }
    if ($p.ExitCode -ne 0) { Warn "The uninstaller exited with $($p.ExitCode)." } else { Write-Host '  uninstalled' }
  }
  Remove-Paths 'Caches and web view data (not your library)' @((Join-Path $env:LOCALAPPDATA $Identifier))
}

function Invoke-DeleteLibrary {
  if (-not (Test-Path $DataDir)) { Write-Host "No library at $DataDir."; return }
  Say 'Deleting your library'
  Write-Host 'This deletes every recording, transcript, note, model, setting and backup in'
  Write-Host "  $DataDir ($(Get-SizeText $DataDir))"
  Write-Host "and the library's key in Windows Credential Manager. It cannot be undone."
  $a = Read-Host 'Type DELETE to delete it'
  if ($a -cne 'DELETE') { Write-Host '  kept'; return }
  Remove-Item -LiteralPath $DataDir -Recurse -Force
  Invoke-Quiet cmdkey @("/delete:master.$Identifier") | Out-Null
  Write-Host '  deleted'
}

function Invoke-RemoveToolchain {
  if (-not (Have 'rustup')) { return }
  $tc = Join-Path $Root 'rust-toolchain.toml'
  if (-not (Test-Path $tc)) { return }
  $m = Select-String -Path $tc -Pattern '^channel\s*=\s*"(.+)"' | Select-Object -First 1
  if (-not $m) { return }
  $pinned = $m.Matches[0].Groups[1].Value
  $installed = @(Invoke-Quiet rustup @('toolchain', 'list')) -join "`n"
  if ($installed -notmatch "(?m)^$([regex]::Escape($pinned))") { return }
  $default = ((@(Invoke-Quiet rustup @('default')) -join ' ') -split ' ')[0]
  if ($default -like "$pinned*") { return }
  if (Confirm-Step "Remove the Rust $pinned toolchain this project pinned (your default, $default, stays)?") {
    & rustup toolchain uninstall $pinned
  }
}

if ($Clean -or $Uninstall) {
  if (-not $Uninstall -and ($DeleteLibrary -or $RemoveCheckout)) { Die '-DeleteLibrary and -RemoveCheckout go with -Uninstall' }
  if ($Uninstall) { Invoke-UninstallApp }
  Invoke-CleanCheckout
  if ($Uninstall) {
    Invoke-RemoveToolchain
    if ($DeleteLibrary) { Invoke-DeleteLibrary }
    elseif (Test-Path $DataDir) {
      Say 'Your library is kept'
      Write-Host "  $DataDir"
      Write-Host '  Reinstalling Dictate opens it again. To delete it, run with -Uninstall -DeleteLibrary.'
    }
    if ($RemoveCheckout) {
      Say 'Removing the source folder'
      if (Invoke-Quiet git @('-C', $Root, 'status', '--porcelain')) { Warn "$Root has changes that are not committed; they will be lost." }
      if (Confirm-Step "Delete $Root (this script included)?") {
        Set-Location (Split-Path $Root -Parent)
        Remove-Item -LiteralPath $Root -Recurse -Force
        Write-Host '  removed. Dictate is gone from this computer.'
        exit 0
      }
      Write-Host '  kept'
    }
  }
  Say 'Done'
  exit 0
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
  $dirty = Invoke-Quiet git @('status', '--porcelain', '--untracked-files=no')
  Invoke-Quiet git @('rev-parse', '--abbrev-ref', '--symbolic-full-name', '@{u}') | Out-Null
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
function Get-InstalledVersion {
  $entry = Get-ItemProperty $uninstallKeys -ErrorAction SilentlyContinue |
    Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'Dictate' } |
    Select-Object -First 1
  if ($entry -and $entry.PSObject.Properties['DisplayVersion']) { $entry.DisplayVersion }
}
$uninstallKeys = @(
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
$OldVersion = Get-InstalledVersion

if ($OldVersion) {
  Write-Host "Installed: Dictate $OldVersion   This checkout: Dictate $NewVersion"
  if ((ConvertTo-Version $OldVersion) -gt (ConvertTo-Version $NewVersion) -and -not $AllowDowngrade -and -not $BuildOnly) {
    Die 'The installed version is newer. Its library may use a database layout this older build cannot read. Run with -AllowDowngrade only if you are sure.'
  }
} else {
  Write-Host "No installed Dictate found; this checkout is Dictate $NewVersion."
}

# Nothing to do if this very commit is what was installed last.
$marker = "$(Invoke-Quiet git @('rev-parse', '--git-path', 'setup-installed'))"
$commit = ''
if ($marker -and -not (Invoke-Quiet git @('status', '--porcelain', '--untracked-files=no'))) { $commit = "$(Invoke-Quiet git @('rev-parse', 'HEAD'))" }
if (-not $BuildOnly -and -not $Force -and $commit -and $OldVersion -eq $NewVersion -and
  (Test-Path -LiteralPath $marker) -and "$(Get-Content -LiteralPath $marker)".Trim() -eq $commit) {
  Say 'Dictate is up to date'
  exit 0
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

# ---- 8. Check the installed app, then delete the build ---------------------------
if ((Get-InstalledVersion) -ne $NewVersion) { Die "Windows does not list Dictate $NewVersion as installed. The build files are kept." }
if ($commit) { Set-Content -LiteralPath $marker -Value $commit -Encoding Ascii }
if (-not $Keep) {
  Say 'Deleting the build files and downloaded dependencies'
  foreach ($p in $BuildFiles) {
    if (-not (Test-Path -LiteralPath $p)) { continue }
    $size = Get-SizeText $p
    try { Remove-Item -LiteralPath $p -Recurse -Force; Write-Host "  $p ($size)" }
    catch { Warn "$p is still in use. You can delete it yourself." }
  }
}

Say "Dictate $NewVersion is installed"
Write-Host "Your library: $DataDir (unchanged)"
if ($backup) { Write-Host "Database backup: $backup" }
Write-Host 'The library is upgraded the first time the new version opens it.'
Write-Host 'Windows SmartScreen may warn about the first run of an unsigned local build; choose More info, then Run anyway.'
