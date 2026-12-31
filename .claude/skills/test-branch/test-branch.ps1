# Run this worktree's build of rpg-app against a copy of the real data, so the real database
# (which a branch may migrate past what the installed release can read) is never touched.
#
#   test-branch.ps1                 build, stop other rpg-app, launch, open the sheet
#   test-branch.ps1 -Fresh          recopy the real config and data first (drops earlier test state)
#   test-branch.ps1 -Seed f.sql     after launch-and-migrate, stop, run f.sql on the test db, relaunch
#   test-branch.ps1 -Stop           stop the test app and exit
#   test-branch.ps1 -NoBuild        skip cargo build
param([switch]$Fresh, [string]$Seed, [switch]$Stop, [switch]$NoBuild)
$ErrorActionPreference = 'Stop'

$root = (git rev-parse --show-toplevel).Trim()
$branch = (git rev-parse --abbrev-ref HEAD).Trim() -replace '[^A-Za-z0-9._-]', '-'
$home_ = Join-Path $env:LOCALAPPDATA "rpg-test-$branch"
$exe = Join-Path $root 'target\debug\rpg-app.exe'
$real = Join-Path $env:APPDATA 'rpg'

function Stop-Rpg {
    $procs = Get-Process rpg-app -ErrorAction SilentlyContinue
    foreach ($p in $procs) { Write-Host "stopping rpg-app $($p.Id) ($($p.Path))"; Stop-Process -Id $p.Id }
    if ($procs) { Start-Sleep -Milliseconds 1500 }
}

function Get-Port {
    $cfg = Join-Path $home_ 'config\config.toml'
    if (Test-Path $cfg) {
        $m = Select-String -Path $cfg -Pattern '^\s*port\s*=\s*(\d+)' | Select-Object -First 1
        if ($m) { return [int]$m.Matches[0].Groups[1].Value }
    }
    return 47474
}

function Start-Test {
    $env:RPG_HOME = $home_
    $p = Start-Process -FilePath $exe -PassThru
    $url = "http://127.0.0.1:$(Get-Port)/"
    for ($i = 0; $i -lt 60; $i++) {
        Start-Sleep -Milliseconds 500
        try { Invoke-WebRequest -UseBasicParsing "${url}api/character" -TimeoutSec 2 | Out-Null; Write-Host "running: pid $($p.Id), sheet at $url"; return $url } catch {}
    }
    throw "the sheet did not come up at $url; see $home_\data\rpg.log"
}

if ($Stop) { Stop-Rpg; return }

# Stop every rpg-app (the installed one or an older test run): they share the sheet's port,
# and Windows won't let cargo replace a running exe.
Stop-Rpg

if (-not $NoBuild) {
    Push-Location $root
    try { cargo build -p rpg-app; if ($LASTEXITCODE) { throw 'cargo build failed' } } finally { Pop-Location }
}

if ($Fresh -and (Test-Path $home_)) { Remove-Item -Recurse -Force $home_ }
if (-not (Test-Path (Join-Path $home_ 'data\rpg.db'))) {
    Write-Host "copying real config and data into $home_"
    New-Item -ItemType Directory -Force (Join-Path $home_ 'data\inbox') | Out-Null
    Copy-Item -Recurse (Join-Path $real 'config') $home_
    # Only the database and seed markers: not the inbox (the real app still owns pending
    # events), the hooks, the log or backups.
    Copy-Item (Join-Path $real 'data\rpg.db') (Join-Path $home_ 'data')
    Get-ChildItem (Join-Path $real 'data') -Filter 'seeded-*.txt' | Copy-Item -Destination (Join-Path $home_ 'data')
}

$url = Start-Test

if ($Seed) {
    # The launch above ran the migrations, so the seed can use the branch's tables.
    Stop-Rpg
    Get-Content -Raw $Seed | sqlite3 (Join-Path $home_ 'data\rpg.db')
    if ($LASTEXITCODE) { throw 'seeding failed' }
    Write-Host "seeded from $Seed"
    $url = Start-Test
}

Start-Process $url
Write-Host "test home: $home_"
