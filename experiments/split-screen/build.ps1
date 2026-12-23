# Builds the driver's package and `pawsplit`, which has it inside.
# -Install puts the program next to PawShell, whose paw menu then has
# "Split Screen…". The driver itself is put in only while a screen is split.
param([Parameter(Mandatory)][string]$Wdk, [switch]$Install)
$ErrorActionPreference = 'Stop'
& "$PSScriptRoot\package.ps1" -Wdk $Wdk
cargo build --release --manifest-path "$PSScriptRoot\Cargo.toml"
if ($LASTEXITCODE) { throw 'cargo' }
if ($Install) {
    $to = "$env:LOCALAPPDATA\Programs\PawShell\pawsplit.exe"
    Copy-Item "$PSScriptRoot\target\release\pawsplit.exe" $to
    "installed: $to"
}
