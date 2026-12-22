# NOTE: Originally written for a Windows dev environment. On macOS/Linux, feel free to port this pipeline to shell scripts or delete db\ and root db.ps1/db.cmd — the Rust shell does not depend on them.

param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Name,

    [string]$DevUrl = 'postgres://super_bot_app:1234@127.0.0.1:5433/super_bot_dev?sslmode=disable',

    [switch]$Force
)

$ErrorActionPreference = 'Stop'

$DbDir         = $PSScriptRoot
$RootDir       = Split-Path -Parent $DbDir
$MigrationsDir = Join-Path $RootDir 'migrations'
$SchemaFile    = Join-Path $DbDir 'schema.prisma'
$EnvFile       = Join-Path $RootDir '.env'
$Utf8NoBom     = [System.Text.UTF8Encoding]::new($false)

function Format-RedactedDbUrl {
    param([string]$Url)

    $uri = $null
    if ([System.Uri]::TryCreate($Url, [System.UriKind]::Absolute, [ref]$uri) -and -not [string]::IsNullOrEmpty($uri.UserInfo)) {
        $builder = [System.UriBuilder]::new($uri)
        $builder.UserName = '***'
        $builder.Password = '***'
        return $builder.Uri.AbsoluteUri
    }
    return ($Url -replace '://[^/@\s]+@', '://***:***@')
}

function Get-PostgresDbName {
    param([string]$Url)

    $uri = $null
    if (-not [System.Uri]::TryCreate($Url, [System.UriKind]::Absolute, [ref]$uri)) {
        return $null
    }
    $scheme = $uri.Scheme.ToLowerInvariant()
    if ($scheme -ne 'postgres' -and $scheme -ne 'postgresql') {
        return $null
    }
    $rawDb = $uri.AbsolutePath.Trim('/')
    if ([string]::IsNullOrWhiteSpace($rawDb) -or $rawDb.Contains('/')) {
        return $null
    }
    $decoded = [System.Uri]::UnescapeDataString($rawDb)
    if ($decoded.Contains('/')) {
        return $null
    }
    return $decoded
}

# Safety guard: refuse to drop a database unless the parsed database name ends with '_dev' (or -Force is passed).
$TargetDbName = Get-PostgresDbName -Url $DevUrl
if (-not $Force -and ($null -eq $TargetDbName -or $TargetDbName -notmatch '^[a-zA-Z0-9_-]+_dev$')) {
    $SafeUrl = Format-RedactedDbUrl -Url $DevUrl
    Write-Host "ERROR: Refusing to drop '$SafeUrl' because the parsed database name does not end with '_dev'. Pass -Force to override." -ForegroundColor Red
    exit 1
}

$SafeName = ($Name.Trim() -replace '[^a-zA-Z0-9_]+', '_').Trim('_')
if ([string]::IsNullOrWhiteSpace($SafeName)) {
    Write-Host 'ERROR: Migration name must contain at least one letter, digit, or underscore.' -ForegroundColor Red
    exit 1
}

$SavedEnv = @{}
function Set-TempEnv {
    param([string]$Key, [string]$Value)
    if (-not $SavedEnv.ContainsKey($Key)) {
        $SavedEnv[$Key] = [Environment]::GetEnvironmentVariable($Key, 'Process')
    }
    [Environment]::SetEnvironmentVariable($Key, $Value, 'Process')
}

# Ensure root .env variables (like DATABASE_URL) are available to Prisma without polluting caller env.
if (Test-Path -LiteralPath $EnvFile) {
    foreach ($line in Get-Content -LiteralPath $EnvFile -Encoding UTF8) {
        $trimmed = $line.Trim()
        if ($trimmed -and -not $trimmed.StartsWith('#') -and $trimmed -match '^(?:export\s+)?([^=]+)=(.*)$') {
            $k = $Matches[1].Trim()
            $v = $Matches[2].Trim()
            if ($v.Length -ge 2 -and (($v.StartsWith('"') -and $v.EndsWith('"')) -or ($v.StartsWith("'") -and $v.EndsWith("'")))) {
                $v = $v.Substring(1, $v.Length - 2)
            }
            if ($null -eq [Environment]::GetEnvironmentVariable($k, 'Process')) {
                Set-TempEnv -Key $k -Value $v
            }
        }
    }
}

if (-not (Get-Command prisma -ErrorAction SilentlyContinue)) {
    Write-Host 'ERROR: prisma CLI not found on PATH (install with: npm install -g prisma@6)' -ForegroundColor Red
    exit 1
}
if (-not (Get-Command sqlx -ErrorAction SilentlyContinue)) {
    Write-Host 'ERROR: sqlx-cli not found on PATH' -ForegroundColor Red
    exit 1
}
if (-not (Test-Path -LiteralPath $SchemaFile)) {
    Write-Host "ERROR: missing schema file: $SchemaFile" -ForegroundColor Red
    exit 1
}

New-Item -ItemType Directory -Path $MigrationsDir -Force | Out-Null

$StderrFile = [System.IO.Path]::GetTempFileName()
Push-Location $DbDir
try {
    Write-Host '1/4 Validating schema.prisma...' -ForegroundColor Cyan
    & prisma validate --schema $SchemaFile
    if ($LASTEXITCODE -ne 0) {
        Write-Host 'ERROR: schema.prisma validation failed' -ForegroundColor Red
        exit 1
    }

    Write-Host '2/4 Replaying existing migrations onto shadow dev DB...' -ForegroundColor Cyan
    Set-TempEnv -Key 'DATABASE_URL' -Value $DevUrl

    $ErrorActionPreference = 'Continue'
        $DropOutput = & sqlx database drop -y 2>&1
        $DropExit = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
        if ($DropExit -ne 0) {
            $DropText = ($DropOutput | Out-String).Trim()
            if ($DropText -notmatch 'does not exist') {
                Write-Host "WARNING: sqlx database drop failed (exit $DropExit): $DropText" -ForegroundColor Yellow
            }
        }

    & sqlx database create
    if ($LASTEXITCODE -ne 0) { exit 1 }

    & sqlx migrate run --source $MigrationsDir
    if ($LASTEXITCODE -ne 0) { exit 1 }

    Write-Host "3/4 Diffing schema.prisma -> SQL ($Name)..." -ForegroundColor Cyan
    Set-TempEnv -Key 'PRISMA_HIDE_UPDATE_MESSAGE' -Value '1'

    # Capture stdout ONLY for SQL; keep stderr separate so warnings never corrupt migrations.
    # Uses --from-schema-datasource so Prisma reads env("DATABASE_URL") instead of exposing credentials on argv.
    $ErrorActionPreference = 'Continue'
    $DiffStdout = & prisma migrate diff `
        --from-schema-datasource $SchemaFile `
        --to-schema-datamodel $SchemaFile `
        --script 2> $StderrFile
    $DiffExit = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'

    $StderrText = (Get-Content -LiteralPath $StderrFile -Raw -Encoding UTF8 -ErrorAction SilentlyContinue)
    if (-not [string]::IsNullOrWhiteSpace($StderrText)) {
        Write-Host $StderrText.Trim() -ForegroundColor DarkYellow
    }

    if ($DiffExit -ne 0) {
        Write-Host 'ERROR: prisma migrate diff failed.' -ForegroundColor Red
        exit 1
    }

    $Sql = ($DiffStdout | Out-String).Trim()
    if ([string]::IsNullOrWhiteSpace($Sql) -or $Sql -eq '-- This is an empty migration.') {
        Write-Host 'No schema changes detected. No migration file created.' -ForegroundColor Yellow
        exit 0
    }

    $Timestamp = (Get-Date).ToUniversalTime().ToString('yyyyMMddHHmmss')
    $FileName  = "${Timestamp}_${SafeName}.sql"
    $OutPath   = Join-Path $MigrationsDir $FileName

    [System.IO.File]::WriteAllText($OutPath, ($Sql -replace "`r`n", "`n") + "`n", $Utf8NoBom)
    Write-Host "4/4 Generated: $OutPath" -ForegroundColor Green

    $Warned = $false
    foreach ($check in @(
        @{ Pattern = 'DROP\s+TABLE';          Msg = 'WARNING: DROP TABLE detected - review carefully before applying!' },
        @{ Pattern = 'DROP\s+COLUMN';         Msg = 'WARNING: DROP COLUMN detected - rewrite to RENAME COLUMN if renaming!' },
        @{ Pattern = 'DROP\s+INDEX';          Msg = 'WARNING: DROP INDEX detected - review carefully before applying!' },
        @{ Pattern = 'DROP\s+SCHEMA';         Msg = 'WARNING: DROP SCHEMA detected - review carefully before applying!' },
        @{ Pattern = 'DELETE\s+FROM';         Msg = 'WARNING: DELETE FROM detected - review carefully before applying!' },
        @{ Pattern = '\bTRUNCATE\b';          Msg = 'WARNING: TRUNCATE detected - review carefully before applying!' },
        @{ Pattern = 'ALTER\s+COLUMN.*\bTYPE\b'; Msg = 'WARNING: ALTER COLUMN TYPE detected - verify cast safety!' }
    )) {
        if ($Sql -match $check.Pattern) {
            Write-Host $check.Msg -ForegroundColor Yellow
            $Warned = $true
        }
    }
    if (-not $Warned) {
        Write-Host 'No destructive statements detected.' -ForegroundColor Green
    }

    Write-Host ''
    Write-Host 'Next steps:' -ForegroundColor White
    Write-Host "  1. Review $OutPath"
    Write-Host '  2. .\db.cmd apply migration'
}
finally {
    if (Test-Path -LiteralPath $StderrFile) {
        Remove-Item -LiteralPath $StderrFile -Force -ErrorAction SilentlyContinue
    }
    foreach ($k in $SavedEnv.Keys) {
        [Environment]::SetEnvironmentVariable($k, $SavedEnv[$k], 'Process')
    }
    Pop-Location
}
