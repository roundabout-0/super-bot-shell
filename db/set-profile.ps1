# NOTE: Originally written for a Windows dev environment. On macOS/Linux, feel free to port this pipeline to shell scripts or delete db\ and root db.ps1/db.cmd — the Rust shell does not depend on them.

if (-not (Test-Path $PROFILE)) { New-Item -ItemType File -Path $PROFILE -Force | Out-Null }
$ProfileText = Get-Content -LiteralPath $PROFILE -Raw -ErrorAction SilentlyContinue
if ($ProfileText -notmatch 'function\s+db\s*\{') {
    Add-Content $PROFILE "`nfunction db { if (Test-Path .\db.cmd) { & .\db.cmd @args } else { Write-Error 'No db.cmd in current folder' } }"
}
. $PROFILE
