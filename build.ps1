param(
    [switch]$All,
    [switch]$None,
    [string[]]$Include,
    [string[]]$Exclude,
    [ValidateSet('check', 'clippy', 'run', 'release', 'save')]
    [string]$Action
)

$ErrorActionPreference = 'Stop'

$RootDir     = $PSScriptRoot
$ModulesDir  = Join-Path $RootDir 'src\modules'
$ConfigFile  = Join-Path $RootDir '.modules.toml'
$Utf8NoBom   = [System.Text.UTF8Encoding]::new($false)

function Get-AvailableModules {
    if (-not (Test-Path -LiteralPath $ModulesDir)) {
        return @()
    }
    $list = @()
    Get-ChildItem -LiteralPath $ModulesDir -Directory | Sort-Object Name | ForEach-Object {
        $name = $_.Name
        if ($name -eq 'commons' -or $name.StartsWith('_') -or $name.StartsWith('.')) { return }
        if (Test-Path -LiteralPath (Join-Path $_.FullName 'mod.rs')) {
            $list += $name
        }
    }
    return $list
}

function Write-ModulesToml {
    param(
        [ValidateSet('all', 'include')]
        [string]$Mode,
        [string[]]$Selected
    )

    $quoted = ($Selected | Sort-Object -Unique | ForEach-Object { "`"$_`"" }) -join ', '
    $content = @(
        '# Managed by build.ps1 (or set SUPER_BOT_MODULES env var to override).'
        '# mode = "all" builds every valid folder in src/modules/.'
        '# mode = "include" builds only the folders listed in `modules`.'
        "mode = `"$Mode`""
        "modules = [$quoted]"
    ) -join "`n"

    [System.IO.File]::WriteAllText($ConfigFile, $content + "`n", $Utf8NoBom)
}

function Resolve-Selection {
    param(
        [string]$RawInput,
        [string[]]$Available
    )

    $tokens = $RawInput -split '[,\s]+' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    if ($tokens.Count -eq 0) {
        return $null
    }

    $picked = @()
    foreach ($tok in $tokens) {
        $idx = 0
        if ([int]::TryParse($tok, [ref]$idx)) {
            if ($idx -lt 1 -or $idx -gt $Available.Count) {
                Write-Host "Invalid module number: $tok (valid: 1..$($Available.Count))" -ForegroundColor Red
                return $null
            }
            $name = $Available[$idx - 1]
        }
        else {
            if ($Available -cnotcontains $tok) {
                Write-Host "Unknown module name: '$tok' (names are case-sensitive)" -ForegroundColor Red
                return $null
            }
            $name = $tok
        }
        if ($picked -cnotcontains $name) {
            $picked += $name
        }
    }
    return $picked
}

$Available = @(Get-AvailableModules)

# Non-interactive CLI path
$SelectedModeCount = @($All.IsPresent, $None.IsPresent, ($null -ne $Include -and $Include.Count -gt 0), ($null -ne $Exclude -and $Exclude.Count -gt 0) | Where-Object { $_ }).Count
if ($SelectedModeCount -gt 1) {
    throw 'Conflicting flags: specify only one of -All, -None, -Include, or -Exclude.'
}

if ($SelectedModeCount -eq 1) {
    if ($All) {
        Write-ModulesToml -Mode 'all' -Selected @()
        Write-Host 'Configured: ALL modules enabled.' -ForegroundColor Green
    }
    elseif ($None) {
        Write-ModulesToml -Mode 'include' -Selected @()
        Write-Host 'Configured: 0 modules (shell only).' -ForegroundColor Yellow
    }
    elseif ($Include) {
        foreach ($m in $Include) {
            if ($Available -cnotcontains $m) { throw "Unknown module in -Include (case-sensitive): $m" }
        }
        $uniqueInclude = @($Include | Sort-Object -Unique)
        Write-ModulesToml -Mode 'include' -Selected $uniqueInclude
        Write-Host "Configured: INCLUDE [$($uniqueInclude -join ', ')]" -ForegroundColor Green
    }
    elseif ($Exclude) {
        foreach ($m in $Exclude) {
            if ($Available -cnotcontains $m) { throw "Unknown module in -Exclude (case-sensitive): $m" }
        }
        $uniqueExclude = @($Exclude | Sort-Object -Unique)
        $kept = @($Available | Where-Object { $uniqueExclude -cnotcontains $_ })
        Write-ModulesToml -Mode 'include' -Selected $kept
        Write-Host "Configured: EXCLUDED [$($uniqueExclude -join ', ')] -> Building [$($kept -join ', ')]" -ForegroundColor Green
    }
}
else {
    Write-Host ''
    Write-Host '=== super_bot Module Pre-Compile Selector ===' -ForegroundColor Cyan
    if ($Available.Count -eq 0) {
        Write-Host '  (No modules discovered under src\modules\)' -ForegroundColor Yellow
    }
    else {
        for ($i = 0; $i -lt $Available.Count; $i++) {
            Write-Host ("  [{0}] {1}" -f ($i + 1), $Available[$i]) -ForegroundColor White
        }
    }
    Write-Host '---------------------------------------------' -ForegroundColor DarkGray
    Write-Host '  [A] Include ALL modules (default)'
    Write-Host '  [E] EXCLUDE specific modules (build the rest)'
    Write-Host '  [I] INCLUDE ONLY specific modules'
    Write-Host '  [N] Shell ONLY (0 modules)'
    Write-Host ''

    while ($true) {
        $rawChoice = Read-Host 'Select mode [A/E/I/N]'
        if ($null -eq $rawChoice) {
            Write-Host 'Input closed (EOF); exiting without modifying .modules.toml.' -ForegroundColor Yellow
            exit 1
        }
        $choice = $rawChoice.Trim().ToUpperInvariant()
        if ($choice -eq '' -or $choice -eq 'A') {
            Write-ModulesToml -Mode 'all' -Selected @()
            Write-Host 'Saved .modules.toml -> mode = "all"' -ForegroundColor Green
            break
        }
        elseif ($choice -eq 'N') {
            Write-ModulesToml -Mode 'include' -Selected @()
            Write-Host 'Saved .modules.toml -> 0 modules (shell only)' -ForegroundColor Yellow
            break
        }
        elseif ($choice -eq 'E') {
            if ($Available.Count -eq 0) {
                Write-ModulesToml -Mode 'include' -Selected @()
                break
            }
            $raw = Read-Host 'Enter module numbers or names to EXCLUDE (comma/space separated)'
            if ($null -eq $raw) {
                Write-Host 'Input closed (EOF); exiting without modifying .modules.toml.' -ForegroundColor Yellow
                exit 1
            }
            $excluded = Resolve-Selection -RawInput $raw -Available $Available
            if ($null -eq $excluded) { continue }
            $kept = @($Available | Where-Object { $excluded -cnotcontains $_ })
            Write-ModulesToml -Mode 'include' -Selected $kept
            Write-Host "Excluded: [$($excluded -join ', ')] | Active: [$($kept -join ', ')]" -ForegroundColor Green
            break
        }
        elseif ($choice -eq 'I') {
            if ($Available.Count -eq 0) {
                Write-ModulesToml -Mode 'include' -Selected @()
                break
            }
            $raw = Read-Host 'Enter module numbers or names to INCLUDE (comma/space separated)'
            if ($null -eq $raw) {
                Write-Host 'Input closed (EOF); exiting without modifying .modules.toml.' -ForegroundColor Yellow
                exit 1
            }
            $included = Resolve-Selection -RawInput $raw -Available $Available
            if ($null -eq $included) { continue }
            Write-ModulesToml -Mode 'include' -Selected $included
            Write-Host "Active modules: [$($included -join ', ')]" -ForegroundColor Green
            break
        }
        else {
            Write-Host 'Please enter A, E, I, or N.' -ForegroundColor Red
        }
    }
}

if (-not $Action) {
    Write-Host ''
    Write-Host 'Run Cargo action:' -ForegroundColor Cyan
    Write-Host '  [1] cargo check'
    Write-Host '  [2] cargo clippy --all-targets -- -D warnings'
    Write-Host '  [3] cargo run'
    Write-Host '  [4] cargo run --release'
    Write-Host '  [5] Save .modules.toml only'
    $rawPick = Read-Host 'Choice [1-5]'
    $pick = if ($null -eq $rawPick) { '5' } else { $rawPick.Trim() }
    $Action = switch ($pick) {
        '1' { 'check' }
        '2' { 'clippy' }
        '3' { 'run' }
        '4' { 'release' }
        default { 'save' }
    }
}

Push-Location $RootDir
try {
    switch ($Action) {
        'check'   { & cargo check; exit $LASTEXITCODE }
        'clippy'  { & cargo clippy --all-targets -- -D warnings; exit $LASTEXITCODE }
        'run'     { & cargo run; exit $LASTEXITCODE }
        'release' { & cargo run --release; exit $LASTEXITCODE }
        'save'    { exit 0 }
    }
}
finally {
    Pop-Location
}
