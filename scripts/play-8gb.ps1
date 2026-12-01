# Starts the title with the settings measured on an 8 GB card (RTX 4060, 2026-11-30): Series S profile,
# the scene at 1080p shown at 1440p, DLSS Quality. On a card whose budget is 6.5 to 8 GiB the layer itself
# shares the card's memory out (host copies of textures held to a third of the budget, 1 GiB of windows
# of title memory in the card's memory, texture pool blocks of 16 MiB): crates\victory-gpu\src\shadow.rs
# `small_card_policy`. The switches below are the rest of the set those runs were made with.
#   .\scripts\play-8gb.ps1 -Exe 'D:\dump\game_scarlett_master.exe'
#     -SeriesX      the Series X profile: it does not fit 8 GB (8.6 against 17-19 frames a second in the city)
#     -FrameGen     DLSS frame generation, 2 frames shown for each one rendered (RTX 40 and later); a fifth
#                   of the card's memory is left to it, as `victory play --framegen` does on its own
#     -Preload      make every shader before the title starts (after an update: about six minutes)
#     -HoldCursor   keep the cursor inside the window and hidden while a pad is played with (for programs
#                   that turn a pad's right stick into mouse motion)
#     -Build diag   another folder under target (default: release, built here if it is missing)
#     -More 'NAME=value;NAME2=value2'   further switches, after all the others
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$SeriesX,
    [switch]$FrameGen,
    [switch]$Preload,
    [switch]$HoldCursor,
    [string]$Build = 'release',
    [string]$More = ''
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$victory = Join-Path $root "target\$Build\victory.exe"
if (-not (Test-Path $victory)) {
    Push-Location $root
    try {
        if ($Build -eq 'diag') { cargo build --locked --profile diag -p victory --features diagnostics }
        else { cargo build --release --locked -p victory }
        if ($LASTEXITCODE -ne 0) { throw 'the build failed' }
    } finally { Pop-Location }
}
$set = @(
    # Compute programs left out: with them the title stopped while loading or drew wrong on this card.
    'VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298,34992f2b65a789a5,7168dd781ca7efb9,71883e40620a567a'
    # Windows of title memory cover only what was asked for in their cell (5.3 GB of them become 3.7).
    'VICTORY_WINDOW_GROW=1'
    'VICTORY_CARD_ROOM_FOR_TARGETS_MB=768'
    'VICTORY_CARD_ROOM_FOR_TARGETS_SETTLE_MS=8000'
    'VICTORY_TEXTURE_ROOM_PERCENT=95'
    'VICTORY_SAMPLED_EVICT=1'
    'VICTORY_TEXSPK_PASS_MS=32'
    'VICTORY_SLOT_EVICT_PERCENT=92'
    'VICTORY_SLOT_EVICT_LOW_PERCENT=88'
    'VICTORY_SLOT_EVICT_MB=64'
    'VICTORY_ROOM_REAL=0'
)
# (the launcher's own numbers for frame generation on from the start; a later switch wins over the 95 above)
if ($FrameGen) { $set += @('VICTORY_TEXTURE_ROOM_PERCENT=80', 'VICTORY_FRAMEGEN_ROOM_RESERVE=1') }
if ($HoldCursor) { $set += 'VICTORY_PAD_HOLDS_CURSOR=1' }
foreach ($pair in $More.Split(';')) { if ($pair -match '^VICTORY_[A-Z0-9_]+=') { $set += $pair } }

$a = @('play', $Exe, '--res', '1080to1440', '--dlss', 'quality')
if (-not $SeriesX) { $a += '--series-s' }
if ($Preload) { $a += '--preload' }
if ($FrameGen) { $a += @('--framegen', '2') }
foreach ($pair in $set) { $a += @('--set', $pair) }
Push-Location $root
try { & $victory @a } finally { Pop-Location }
