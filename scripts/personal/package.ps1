[CmdletBinding()]
param(
    [switch]$DryRun,
    [string]$OutputRoot = ''
)

$ErrorActionPreference = 'Stop'
if (-not $OutputRoot) { $OutputRoot = Join-Path $PSScriptRoot 'dist' }
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$outputRootPath = [IO.Path]::GetFullPath($OutputRoot)
$out = Join-Path $outputRootPath 'yaoyao-personal'
$web = Join-Path $repo 'web'
$dist = Join-Path $web 'dist'
$releaseExe = Join-Path $repo 'target\release\agent.exe'
$config = Join-Path $repo 'examples\personal\config.toml'

function Invoke-Native([string]$File, [string[]]$Arguments) {
    $savedEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $File @Arguments 2>&1 | ForEach-Object { Write-Host $_ }
        return $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $savedEap
    }
}

function Show-Manifest {
    Write-Output 'package manifest:'
    foreach ($name in 'agent.exe', '启动爻爻.cmd', 'config.example.toml', 'README.txt', 'backup.ps1', 'diagnose.ps1', 'web\dist') {
        Write-Output "  $name"
    }
    Write-Output "output=$out"
}

if ($DryRun) {
    Write-Output 'package: dry-run'
    Show-Manifest
    exit 0
}

$index = Join-Path $dist 'index.html'
$stale = -not (Test-Path -LiteralPath $index -PathType Leaf)
if (-not $stale) {
    $builtAt = (Get-Item -LiteralPath $index).LastWriteTime
    $newestSource = Get-ChildItem (Join-Path $web 'src') -Recurse -File |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($newestSource -and $newestSource.LastWriteTime -gt $builtAt) { $stale = $true }
    foreach ($name in 'index.html', 'package.json', 'pnpm-lock.yaml', 'vite.config.ts', 'tsconfig.json') {
        $candidate = Join-Path $web $name
        if ((Test-Path -LiteralPath $candidate) -and (Get-Item -LiteralPath $candidate).LastWriteTime -gt $builtAt) {
            $stale = $true
        }
    }
}

if ($stale) {
    $pnpm = Get-Command pnpm -ErrorAction SilentlyContinue
    if (-not $pnpm) { throw 'package: web/dist is stale and pnpm is not installed' }
    Push-Location $web
    try {
        if (-not (Test-Path -LiteralPath (Join-Path $web 'node_modules'))) {
            if ((Invoke-Native $pnpm.Source @('install')) -ne 0) { throw 'package: pnpm install failed' }
        }
        if ((Invoke-Native $pnpm.Source @('build')) -ne 0) { throw 'package: pnpm build failed' }
    } finally {
        Pop-Location
    }
}

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) { throw 'package: cargo is not installed' }
Push-Location $repo
$savedRustflags = $env:RUSTFLAGS
try {
    # The clean-machine V3 run had no VC++ redistributable: agent.exe exited
    # before listening, and the staged worker silently failed its handshake.
    # The package must not depend on a runtime the target may not have, so the
    # release binary (and the worker, which is a copy of it) is linked against
    # the static MSVC CRT. This applies to the package build only; ordinary
    # source builds keep the default toolchain flags.
    $env:RUSTFLAGS = if ($env:RUSTFLAGS) {
        "$env:RUSTFLAGS -C target-feature=+crt-static"
    } else {
        '-C target-feature=+crt-static'
    }
    if ((Invoke-Native $cargo.Source @('build', '--release', '-p', 'agent')) -ne 0) {
        throw 'package: cargo build --release -p agent failed'
    }
} finally {
    $env:RUSTFLAGS = $savedRustflags
    Pop-Location
}
if (-not (Test-Path -LiteralPath $releaseExe -PathType Leaf)) { throw "package: missing $releaseExe" }
$releasePe = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($releaseExe))
if ($releasePe -match 'VCRUNTIME140') {
    throw 'package: agent.exe still imports the VC++ runtime; the clean-machine package must use the static CRT'
}

New-Item -ItemType Directory -Force -Path $out | Out-Null
Copy-Item -LiteralPath $releaseExe -Destination (Join-Path $out 'agent.exe') -Force
Copy-Item -LiteralPath $config -Destination (Join-Path $out 'config.example.toml') -Force
# The backup and diagnostic helpers ship beside agent.exe so a clean machine can
# run them without a source tree; diagnose.ps1 prefers that local binary.
foreach ($script in 'backup.ps1', 'diagnose.ps1') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $script) -Destination (Join-Path $out $script) -Force
}

$webOut = Join-Path $out 'web\dist'
if (Test-Path -LiteralPath $webOut) {
    $outPrefix = [IO.Path]::GetFullPath($out).TrimEnd('\') + '\'
    $webResolved = [IO.Path]::GetFullPath($webOut)
    if (-not $webResolved.StartsWith($outPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "package: refusing to replace a path outside $out"
    }
    Remove-Item -LiteralPath $webOut -Recurse -Force
}
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $webOut) | Out-Null
Copy-Item -LiteralPath $dist -Destination $webOut -Recurse -Force

$launcher = @('@echo off', 'setlocal', 'cd /d "%~dp0"', 'agent.exe web --port 7441') -join "`r`n"
[IO.File]::WriteAllText((Join-Path $out '启动爻爻.cmd'), $launcher + "`r`n", (New-Object System.Text.UTF8Encoding($false)))

$readmeLines = @(
    '爻爻 personal package',
    '====================',
    '',
    'Contents',
    '  agent.exe, 启动爻爻.cmd, web\dist',
    '  config.example.toml   profile template; copy it, do not edit in place',
    '  backup.ps1, diagnose.ps1',
    '  README.txt',
    '',
    'Requirements',
    '  - Windows 10/11 (64-bit)',
    '  - An OpenAI-compatible model endpoint',
    '  - Administrator rights once, for the AppContainer setup',
    '  - No separate VC++ redistributable: agent.exe uses the static MSVC runtime',
    '',
    'Step 1. Choose a daily workspace',
    '  Create a folder for the files the agent may touch, for example:',
    '    mkdir "%USERPROFILE%\yaoyao-daily"',
    '  Do not use this package folder as the workspace: the model can write there,',
    '  and the package itself should stay unchanged.',
    '',
    'Step 2. Put the personal configuration outside the workspace',
    '    mkdir "%LOCALAPPDATA%\yaoyao-agent"',
    '    copy config.example.toml "%LOCALAPPDATA%\yaoyao-agent\personal-config.toml"',
    '',
    'Step 3. Set the environment, then open a new window before use',
    '    setx AGENT_WORKSPACE_DIR "%USERPROFILE%\yaoyao-daily"',
    '    setx AGENT_USER_CONFIG "%LOCALAPPDATA%\yaoyao-agent\personal-config.toml"',
    '    setx AGENT_PROFILE coding',
    '    setx AGENT_SANDBOX app-container',
    '    setx AGENT_SANDBOX_NETWORK deny',
    '    setx AGENT_MODEL_PROVIDER openai',
    '    setx AGENT_MODEL_BASE_URL <endpoint>',
    '    setx AGENT_MODEL_NAME <model>',
    '    setx AGENT_MODEL_API_KEY <key>',
    '  setx writes user-level variables. Keep the key in the environment only: do',
    '  not paste it into 启动爻爻.cmd, this README, or any file in the workspace.',
    '  Leave AGENT_DATA_DIR unset so events and snapshots go to',
    '  %LOCALAPPDATA%\yaoyao-agent\<workspace-hash>\.',
    '',
    'Step 4. Prepare AppContainer once, in an elevated PowerShell in this folder',
    '    .\agent.exe sandbox setup',
    '    .\agent.exe sandbox status',
    '  Expected: nul_device=granted, then a "traverse-only: <path> granted" line for',
    '  C:\Users and C:\ProgramData. sandbox status exits 0 only when every one of',
    '  those grants is present; a missing traverse line makes shell.run fail with',
    '  exit 70 (Access is denied) even when doctor says healthy.',
    '  shell.run then executes in the AppContainer with sandbox network deny; model',
    '  requests are made by agent.exe itself. Run setup again after updating this',
    '  package: it also grants the machine-wide traversal entries a workspace under',
    '  C:\Users (or C:\ProgramData) needs.',
    '',
    'Step 5. Start the GUI',
    '  Double-click 启动爻爻.cmd. It binds 127.0.0.1:7441 only and prints a one-time',
    '  token URL; open it if the browser does not open by itself.',
    '',
    'Daily use',
    '  - A pending approval survives closing the console: relaunch, open the same',
    '    session, approve there.',
    '  - 已交付 (delivered) is not 已验证 (verified). A task is verified only when a',
    '    recorded check passes:',
    '      agent.exe verify --session <id> -- <program> [args...]',
    '    已验证完成 says that recorded check passed for the current files; it does not',
    '    prove every step the request asked for was carried out. If the process itself',
    '    is part of acceptance, make the recorded check test that process too.',
    '  - The independent review is a deterministic rulebook (security_review/rules/1),',
    '    not a model. It clears ordinary work and refuses an action that names a',
    '    credential path (for example id_rsa or .aws/credentials). A passing check',
    '    plus a passing review reaches 已验证完成; a refused review blocks the result.',
    '',
    'Profiles',
    '  config.example.toml defines safe, coding, coding-online, research and',
    '  autonomous. Step 3 selects coding (approval before shell.run, network deny).',
    '  coding-online and autonomous are for runs that need web.request: set',
    '  AGENT_SANDBOX_NETWORK=internet as well, or web.request is not offered.',
    '  autonomous raises no approval cards and uses the [completion] command as its',
    '  done check; grant the toolchain with `agent.exe sandbox setup --readonly`',
    '  when that check runs inside AppContainer; use it only for a trusted workspace.',
    '',
    'Backup',
    '    powershell -ExecutionPolicy Bypass -File .\backup.ps1',
    '  Writes a zip with a per-file SHA-256 manifest under',
    '  %LOCALAPPDATA%\yaoyao-agent\backups and leaves the source data in place.',
    '  It can run while the GUI is open; the event log is read through a shared handle.',
    '',
    'Diagnostics',
    '    powershell -ExecutionPolicy Bypass -File .\diagnose.ps1',
    '  Writes a zip under %LOCALAPPDATA%\yaoyao-agent\diagnostics with doctor.txt,',
    '  metrics.txt, a redacted export of the latest session and manifest.json.',
    '  Values of environment variables matching KEY/TOKEN/SECRET are replaced with',
    '  [REDACTED] before zipping.',
    '',
    'Removal',
    '  Delete this folder to remove the program. Data under',
    '  %LOCALAPPDATA%\yaoyao-agent is not deleted; take a backup first.',
    '',
    'This package contains no API key, event log, .agent-data directory, developer',
    'start.local.ps1, cargo or pnpm.'
)
[IO.File]::WriteAllText((Join-Path $out 'README.txt'), ($readmeLines -join "`r`n") + "`r`n", (New-Object System.Text.UTF8Encoding($false)))

Show-Manifest
