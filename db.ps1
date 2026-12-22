# NOTE: Originally written for a Windows dev environment. On macOS/Linux, feel free to port this pipeline to shell scripts or delete db\ and root db.ps1/db.cmd — the Rust shell does not depend on them.

param(
    [Parameter(Position = 0)]
    [string]$Command = 'help',

    [Parameter(Position = 1)]
    [string]$Target,

    [switch]$Prepare,
    [switch]$SkipDriftCheck,
    [string]$DatabaseUrl,
    [string]$DevUrl
)

$ErrorActionPreference = 'Stop'
$DbDir = Join-Path $PSScriptRoot 'db'

switch ($Command.ToLowerInvariant()) {
    'migrate' {
        $Name = if ([string]::IsNullOrWhiteSpace($Target)) { 'schema' } else { $Target }
        $Params = @{ Name = $Name }
        if ($DevUrl) { $Params.DevUrl = $DevUrl }

        & (Join-Path $DbDir 'migrate.ps1') @Params
        exit $LASTEXITCODE
    }

    'apply' {
        if ($Target -and $Target.ToLowerInvariant() -ne 'migration' -and $Target.ToLowerInvariant() -ne 'migrations') {
            Write-Host "Unknown target '$Target'. Usage: .\db.cmd apply migration [-Prepare] [-SkipDriftCheck]" -ForegroundColor Red
            exit 1
        }

        $Params = @{}
                if ($Prepare)        { $Params.Prepare        = $true }
                if ($SkipDriftCheck) { $Params.SkipDriftCheck = $true }
                if ($DatabaseUrl)    { $Params.DatabaseUrl    = $DatabaseUrl }
                if ($DevUrl) {
                    Write-Host "WARNING: -DevUrl is not used by 'apply' and will be ignored." -ForegroundColor Yellow
                }

                & (Join-Path $DbDir 'apply.ps1') @Params
        exit $LASTEXITCODE
    }

    'check-drift' {
        $Params = @{}
        if ($DatabaseUrl) { $Params.DatabaseUrl = $DatabaseUrl }

        & (Join-Path $DbDir 'check-drift.ps1') @Params
        exit $LASTEXITCODE
    }

    default {
        Write-Host 'Usage:' -ForegroundColor White
        Write-Host '  .\db.cmd migrate <name>                 Generate SQL migration from db\schema.prisma (e.g. .\db.cmd migrate init)'
        Write-Host '  .\db.cmd apply migration [-Prepare]     Apply pending SQLx migrations (+ optional cargo sqlx prepare)'
        Write-Host '  .\db.cmd check-drift                    Check for pending migrations and live DB vs schema.prisma drift'
        exit $(if ($Command -eq 'help') { 0 } else { 1 })
    }
}
