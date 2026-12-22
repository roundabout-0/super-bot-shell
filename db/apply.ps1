# NOTE: Originally written for a Windows dev environment. On macOS/Linux, feel free to port this pipeline to shell scripts or delete db\ and root db.ps1/db.cmd — the Rust shell does not depend on them.

param(
    [string]$DatabaseUrl,
    [switch]$Prepare,
    [switch]$SkipDriftCheck
)

$ErrorActionPreference = 'Stop'

$DbDir         = $PSScriptRoot
$RootDir       = Split-Path -Parent $DbDir
$MigrationsDir = Join-Path $RootDir 'migrations'
$EnvFile       = Join-Path $RootDir '.env'

function Resolve-DatabaseUrl {
    param([string]$ExplicitUrl, [string]$DotEnvPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitUrl)) { return $ExplicitUrl }
    if (-not [string]::IsNullOrWhiteSpace($env:DATABASE_URL)) { return $env:DATABASE_URL }

    if (Test-Path -LiteralPath $DotEnvPath) {
        foreach ($Line in Get-Content -LiteralPath $DotEnvPath) {
            $Trimmed = $Line.Trim()
            if ($Trimmed -eq '' -or $Trimmed.StartsWith('#')) { continue }
            if ($Trimmed -match '^(?:export\s+)?DATABASE_URL\s*=\s*(.+)$') {
                $Val = $Matches[1].Trim()
                if ($Val.Length -ge 2 -and (($Val.StartsWith('"') -and $Val.EndsWith('"')) -or ($Val.StartsWith("'") -and $Val.EndsWith("'")))) {
                    $Val = $Val.Substring(1, $Val.Length - 2)
                }
                if (-not [string]::IsNullOrWhiteSpace($Val)) { return $Val }
            }
        }
    }

    throw 'DATABASE_URL not found. Pass -DatabaseUrl, set $env:DATABASE_URL, or configure DATABASE_URL in .env.'
}

if (-not (Get-Command sqlx -ErrorAction SilentlyContinue)) {
    Write-Host 'ERROR: sqlx-cli not found on PATH.' -ForegroundColor Red
    Write-Host 'Install with: cargo install sqlx-cli --no-default-features --features rustls,postgres' -ForegroundColor Yellow
    exit 1
}

New-Item -ItemType Directory -Path $MigrationsDir -Force | Out-Null
$TargetDb = Resolve-DatabaseUrl -ExplicitUrl $DatabaseUrl -DotEnvPath $EnvFile

$PrevDb = $env:DATABASE_URL
$env:DATABASE_URL = $TargetDb
try {
    Write-Host '1/3 Checking migration status before apply...' -ForegroundColor Cyan
    & sqlx migrate info --source $MigrationsDir
    if ($LASTEXITCODE -ne 0) {
        Write-Host 'ERROR: sqlx migrate info failed' -ForegroundColor Red
        exit 1
    }

    Write-Host ''
    Write-Host '2/3 Applying pending migrations...' -ForegroundColor Cyan
    & sqlx migrate run --source $MigrationsDir
    if ($LASTEXITCODE -ne 0) {
        Write-Host 'ERROR: sqlx migrate run failed' -ForegroundColor Red
        exit 1
    }

    Write-Host ''
    Write-Host 'Updated migration status:' -ForegroundColor Green
    & sqlx migrate info --source $MigrationsDir
    if ($LASTEXITCODE -ne 0) { exit 1 }

    if ($Prepare) {
        Write-Host ''
        Write-Host 'Refreshing offline SQLx query cache (.sqlx/)...' -ForegroundColor Cyan
        Push-Location $RootDir
        try {
            & cargo sqlx prepare
            if ($LASTEXITCODE -ne 0) {
                Write-Host 'ERROR: cargo sqlx prepare failed' -ForegroundColor Red
                exit 1
            }
        }
        finally {
            Pop-Location
        }
    }

    if (-not $SkipDriftCheck) {
        Write-Host ''
        Write-Host '3/3 Verifying live DB matches schema.prisma (drift check)...' -ForegroundColor Cyan
        & (Join-Path $DbDir 'check-drift.ps1')
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
}
finally {
    $env:DATABASE_URL = $PrevDb
}
