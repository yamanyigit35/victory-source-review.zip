$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$repo = Join-Path $env:LOCALAPPDATA "AmericasLauncher\sources\nvidia"
$patchRoot = $PSScriptRoot
if (-not (Test-Path -LiteralPath $repo)) { throw "NVIDIA kaynak klasoru bulunamadi: $repo" }

$items = @(
    @{ Relative = "crates\victory-shader\src\emit\validator.rs"; ExpectedOriginalSha256 = "6679ce0d27fd87ded988f4ba3bde023be439b4e41cb46ee768a064c55c2bf2f2" }`n    @{ Relative = "crates\victory-gpu\src\shader_cache.rs"; ExpectedOriginalSha256 = "cbb6b59e25b932ab151f883481592fa75559d58251415db7a09a102d3d8b372c" }`n    @{ Relative = "crates\victory-shader\Cargo.toml"; ExpectedOriginalSha256 = "dac0f4f5bf0420c770c52e883b984eadb5d9d2cda980a0c635d77d56b5d4d714" }`n)

# Verify all three inputs before changing any file.
foreach ($item in $items) {
    $target = Join-Path $repo $item.Relative
    $source = Join-Path $patchRoot $item.Relative
    if (-not (Test-Path -LiteralPath $target -PathType Leaf)) { throw "Kaynak dosya bulunamadi: $target" }
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Yama dosyasi bulunamadi: $source" }
    $actual = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $item.ExpectedOriginalSha256) {
        throw "Dosya surumu eslesmiyor: $target`nBeklenen: $($item.ExpectedOriginalSha256)`nBulunan: $actual`nHicbir dosya degistirilmedi. Once mevcut durumu inceleyelim."
    }
}

$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$backupRoot = Join-Path $repo "backup-validator-ffi-fix-$stamp"
New-Item -ItemType Directory -Path $backupRoot -Force | Out-Null
$changed = @()
try {
    foreach ($item in $items) {
        $target = Join-Path $repo $item.Relative
        $source = Join-Path $patchRoot $item.Relative
        $backup = Join-Path $backupRoot $item.Relative
        New-Item -ItemType Directory -Path (Split-Path -Parent $backup) -Force | Out-Null
        Copy-Item -LiteralPath $target -Destination $backup -Force
        Copy-Item -LiteralPath $source -Destination $target -Force
        $changed += $item.Relative
        Write-Host "Guncellendi: $($item.Relative)"
    }
}
catch {
    Write-Warning "Hata oldu; degistirilen dosyalar yedekten geri aliniyor."
    foreach ($relative in $changed) {
        $target = Join-Path $repo $relative
        $backup = Join-Path $backupRoot $relative
        if (Test-Path -LiteralPath $backup) { Copy-Item -LiteralPath $backup -Destination $target -Force }
    }
    throw
}

Write-Host ""
Write-Host "Validator FFI duzeltmeleri uygulandi."
Write-Host "Yedekler: $backupRoot"
Write-Host "Sonraki adim: cargo build --locked --release -p victory"
