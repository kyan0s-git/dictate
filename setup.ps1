# Builds Dictate from this folder, installs it, and removes everything the build needed.
#   powershell -ExecutionPolicy Bypass -File setup.ps1 [-Keep] [-Force]
# It is scripts\upgrade.ps1 without the look for a newer version.
param([switch]$Keep, [switch]$Force)
& (Join-Path $PSScriptRoot 'scripts\upgrade.ps1') -NoPull -Keep:$Keep -Force:$Force
exit $LASTEXITCODE
