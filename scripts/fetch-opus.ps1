# Fetches and SHA-256 verifies official libopus 1.5.2 into third_party/opus-1.5.2
param(
    [string]$Version = "1.5.2",
    [string]$ExpectedSha256 = "65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$ThirdParty = Join-Path $RepoRoot "third_party"
$Tarball = Join-Path $ThirdParty "opus-$Version.tar.gz"
$TargetDir = Join-Path $ThirdParty "opus-$Version"
$Url = "https://downloads.xiph.org/releases/opus/opus-$Version.tar.gz"

if (Test-Path (Join-Path $TargetDir "CMakeLists.txt")) {
    Write-Host "libopus $Version already present at $TargetDir"
    exit 0
}

New-Item -ItemType Directory -Force -Path $ThirdParty | Out-Null
Write-Host "Downloading $Url ..."
Invoke-WebRequest -Uri $Url -OutFile $Tarball -UseBasicParsing

$ActualHash = (Get-FileHash -Algorithm SHA256 -Path $Tarball).Hash.ToLowerInvariant()
if ($ActualHash -ne $ExpectedSha256.ToLowerInvariant()) {
    Remove-Item -Force $Tarball
    throw "SHA-256 mismatch! Expected $ExpectedSha256, got $ActualHash"
}

Write-Host "SHA-256 verified ($ActualHash). Extracting..."
tar -xzf $Tarball -C $ThirdParty
Remove-Item -Force $Tarball
Write-Host "Done: $TargetDir"
