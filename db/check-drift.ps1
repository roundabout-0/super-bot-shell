# NOTE: Originally written for a Windows dev environment. On macOS/Linux, feel free to port this pipeline to shell scripts or delete db\ and root db.ps1/db.cmd — the Rust shell does not depend on them.

param(
    [string]$DatabaseUrl
)

$ErrorActionPreference = 'Stop'

$DbDir         = $PSScriptRoot
$RootDir       = Split-Path -Parent $DbDir
$MigrationsDir = Join-Path $RootDir 'migrations'
$SchemaFile    = Join-Path $DbDir 'schema.prisma'
$EnvFile       = Join-Path $RootDir '.env'

function Resolve-DatabaseUrl {
    param([string]$ExplicitUrl, [string]$DotEnvPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitUrl)) { return $ExplicitUrl }
    if (-not [string]::IsNullOrWhiteSpace($env:DATABASE_URL)) { return $env:DATABASE_URL }

    if (Test-Path -LiteralPath $DotEnvPath) {
            foreach ($Line in Get-Content -LiteralPath $DotEnvPath -Encoding UTF8) {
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

if (-not (Get-Command prisma -ErrorAction SilentlyContinue)) {
    Write-Host 'ERROR: prisma CLI not found on PATH' -ForegroundColor Red
    exit 1
}

New-Item -ItemType Directory -Path $MigrationsDir -Force | Out-Null
$TargetDb = Resolve-DatabaseUrl -ExplicitUrl $DatabaseUrl -DotEnvPath $EnvFile

$PrevDb = $env:DATABASE_URL
$PrevHide = $env:PRISMA_HIDE_UPDATE_MESSAGE
$env:DATABASE_URL = $TargetDb
$HasIssue = $false

try {
    # 1. Check for unapplied SQLx migrations
    if (Get-Command sqlx -ErrorAction SilentlyContinue) {
        $ErrorActionPreference = 'Continue'
        $InfoLines = & sqlx migrate info --source $MigrationsDir 2>&1
        $SqlxExit  = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'

        if ($SqlxExit -ne 0) {
            $InfoLines | ForEach-Object { Write-Host $_ -ForegroundColor Red }
            exit 1
        }
        $Pending = @($InfoLines | Where-Object { $_ -match '/pending\s*$' })
                if ($Pending.Count -gt 0) {
                    Write-Host 'DRIFT: Unapplied pending SQLx migrations found:' -ForegroundColor Yellow
                    $Pending | ForEach-Object { Write-Host "  $_" -ForegroundColor Yellow }
                    $HasIssue = $true
                }
            }
            else {
                Write-Host 'WARNING: sqlx-cli not found on PATH; skipping pending migration check.' -ForegroundColor Yellow
            }

    # 2. Diff live DB against schema.prisma (reads DATABASE_URL from process env to avoid argv credential exposure)
    $env:PRISMA_HIDE_UPDATE_MESSAGE = '1'
    $ErrorActionPreference = 'Continue'
    $DiffRaw  = & prisma migrate diff --from-schema-datasource $SchemaFile --to-schema-datamodel $SchemaFile --script --exit-code 2>&1
    $ExitCode = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    $DiffText = ($DiffRaw | Out-String).Trim()

    if ($ExitCode -eq 0) {
        if (-not $HasIssue) {
            Write-Host 'OK: Live database is 100% synced with schema.prisma (no drift).' -ForegroundColor Green
            exit 0
        }
        exit 1
    }
    elseif ($ExitCode -eq 2) {
        Write-Host 'DRIFT DETECTED between live database and schema.prisma:' -ForegroundColor Red
        Write-Host $DiffText -ForegroundColor Yellow
        exit 1
    }
    else {
        Write-Host 'ERROR: prisma migrate diff failed:' -ForegroundColor Red
        Write-Host $DiffText -ForegroundColor Red
        exit $ExitCode
    }
}
finally {
    $env:DATABASE_URL = $PrevDb
    $env:PRISMA_HIDE_UPDATE_MESSAGE = $PrevHide
}
