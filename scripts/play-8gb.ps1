# Starts the title with the settings measured on an 8 GB card (RTX 4060, 2026-11-30): Series S profile,
# the scene at 720p brought to 1080p by DLSS Quality (that profile's own size). On a card whose budget is 6.5 to 8 GiB the layer itself
# shares the card's memory out (host copies of textures held to a third of the budget, 1 GiB of windows
# of title memory in the card's memory, textures outside pool blocks, the title's buffers on the card
# before textures): crates\victory-gpu\src\shadow.rs `small_card_policy`. The switches below are the rest
# of the set those runs were made with.
#   .\scripts\play-8gb.ps1 -Exe 'D:\dump\game_scarlett_master.exe'
#     -SeriesX      the Series X profile: it does not fit 8 GB (8.6 against 17-19 frames a second in the city)
#     -Lab          PortWatch Lab's rule: the Series X profile, the scene at 1440p shown at 4K, DLSS Quality,
#                   no frame generation (9.6 frames a second on the RTX 4060, 2026-12-01); the window shows
#                   the 4K picture fitted to a smaller screen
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
    [switch]$Lab,
    [switch]$FrameGen,
    [switch]$Preload,
    [switch]$HoldCursor,
    [string]$Build = 'release',
    [string]$More = ''
)
$ErrorActionPreference = 'Stop'
if ($Lab -and $FrameGen) { throw '-Lab is without frame generation (the rule)' }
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

# NVIDIA's files where scripts\get-nvidia-sdks.ps1 puts them in a source tree: `victory play` looks beside
# victory.exe and in its own folder (`victory get-dlss`), not here, and without them it starts with DLSS off.
$streamline = Join-Path $root 'nvidia-sdk\Streamline\bin\x64'
if (-not $env:VICTORY_STREAMLINE_DIR -and (Test-Path (Join-Path $streamline 'sl.interposer.dll'))) {
    $env:VICTORY_STREAMLINE_DIR = $streamline
}
$a = @('play', $Exe, '--res', $(if ($Lab) { '4k' } else { '1080to1440' }), '--dlss', 'quality')
if (-not $SeriesX -and -not $Lab) { $a += '--series-s' }
if ($Preload) { $a += '--preload' }
if ($FrameGen) { $a += @('--framegen', '2') }
foreach ($pair in $set) { $a += @('--set', $pair) }
Push-Location $root
try { & $victory @a } finally { Pop-Location }
