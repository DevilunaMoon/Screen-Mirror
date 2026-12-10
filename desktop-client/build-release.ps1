<#
.SYNOPSIS
    Builds the standalone Screen Mirror Windows executable (.exe) and, if WiX / cargo-wix
    is available, packages the Windows Installer (.msi).
#>
[CmdletBinding()]
param(
    [switch]$SkipMsi
)

$ErrorActionPreference = "Stop"
Push-Location $PSScriptRoot

try {
    Write-Host "==> Building Screen Mirror (release)..." -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }

    $exePath = Join-Path $PSScriptRoot "target\release\screen-mirror.exe"
    if (-not (Test-Path $exePath)) {
        throw "Expected executable not found at $exePath"
    }

    $exeSizeMb = [math]::Round((Get-Item $exePath).Length / 1MB, 2)
    Write-Host "==> Built standalone executable: $exePath ($exeSizeMb MB)" -ForegroundColor Green

    if (-not $SkipMsi) {
        $hasCargoWix = $null -ne (Get-Command cargo-wix -ErrorAction SilentlyContinue)
        $hasCandle = $null -ne (Get-Command candle -ErrorAction SilentlyContinue)
        if ($hasCargoWix -and $hasCandle) {
            Write-Host "==> Building Windows Installer (.msi) via cargo-wix..." -ForegroundColor Cyan
            cargo wix --no-build --nocapture
            if ($LASTEXITCODE -ne 0) {
                throw "cargo wix failed with exit code $LASTEXITCODE"
            }
            $msi = Get-ChildItem (Join-Path $PSScriptRoot "target\wix\*.msi") -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($msi) {
                Write-Host "==> Built MSI installer: $($msi.FullName)" -ForegroundColor Green
            }
        } else {
            Write-Host "==> Skipping .msi build (install WiX Toolset v3 + 'cargo install cargo-wix' to generate MSI)." -ForegroundColor Yellow
        }
    }
} finally {
    Pop-Location
}

