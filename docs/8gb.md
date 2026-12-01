# VIctory-8GB: what this fork changes

A fork of [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA),
taken at its release `v2026.11.30.02`, for cards with 8 GB of video memory.
Everything else is that project's work and its README applies unchanged.

**This repository contains no game files, code or assets**, as upstream's does not
([asset-policy.md](asset-policy.md)).

## Measured on one PC

GeForce RTX 4060 8 GB, Core i9-12900K, 32 GB, Windows 11, driver 621.40. The same save and the
same recorded pad route every run: the city at night, on foot. Series S profile, the scene at
1080p shown at 1440p, DLSS Quality, no frame generation unless said.

| Run | Rendered frames a second | The card's memory |
| --- | --- | --- |
| This fork, other programs closed | 18.9 (16.8 to 19.7) | 6.7 of 7.1 GB |
| This fork, a browser and a chat program open | 16.9 (16.5 to 17.8) | 6.6 of 6.9 GB |
| This fork with DLSS frame generation 2x | 16.5 rendered, 33 shown | 6.4 of 7.0 GB |
| This fork, Series X profile | 8.6 | over the budget |

The unchanged upstream release was not measured on this PC on the same day, so that table says
what the fork does, not how much of it is the fork's own.

Since 2026-12-01 textures are no longer cut from pool blocks on an 8 GB card (see below). The
same route, five minutes a run, runs of one night:

| Run | Before | After |
| --- | --- | --- |
| Series S profile, 1080p shown at 1440p, DLSS Quality | 16.7 and 17.7 | 18.3 |
| Series X profile, 1440p shown at 4K, DLSS Quality, ray tracing on (PortWatch Lab's rule) | 4.5 to 5.4 (four runs) | 9.4 (9.0 and 9.2 in two more runs) |

By the Lab's rule the card is still 250 to 550 MB over its budget of 6.9 GB (render targets alone
take 2.7 GB of it), so 8 GB do not hold that profile; the frame is no longer 130 to 170 ms of card
time, though, but about 50.

## The changes

**An 8 GB card is run as one** (`crates/victory-gpu/src/shadow.rs` `small_card_policy`,
`crates/victory-gpu/src/resource.rs`). Where the system gives the card a budget of 6.5 to 8 GiB:

- host copies of the title's textures are held to a third of the budget
  (`VICTORY_TEXTURE_BUDGET_MB` sets another number, `0` none);
- 1 GiB of windows of title memory may live in the card's memory, where upstream gives such a
  card none (`VICTORY_CARD_WINDOWS_MB` sets another number). What does not fit is read over the
  bus, which is slower;
- `VICTORY_SMALL_CARD=0` turns both off, `=1` turns them on for any card.

Cards with more memory are not touched.

**Texture pool blocks of 16 MiB on such a card** (`crates/victory-gpu/src/pool.rs`,
`VICTORY_POOL_BLOCK_MB` = 16, 32 or 64; 64 on every other card). A block goes back to the system
only when nothing of it is in use; with 64 MiB blocks about 230 MB more of the card lay free
inside them (3264 MB of blocks for 2405 MB of textures against 3136 MB for 2506 MB).

**Textures outside pool blocks on such a card** (`crates/victory-gpu/src/pool.rs` `small_only`,
`VICTORY_TEXTURE_POOL` = `small`, `1` for all in blocks as on other cards, `0` for none). On a
full card the sweep lets go of textures all the time, and what is left lies thin over all the
blocks: 1,374 MB of textures in 2,512 MB of blocks, 69 of 157 blocks under a quarter full, a
gigabyte of the card free inside them while the system moved render targets and buffers to the
PC's memory. Each texture is an allocation of its own now and gives its memory back when it
goes; only textures placed at multiples of 4 KiB stay in blocks (the launcher places none so).
The launcher no longer sets `VICTORY_TEXTURE_POOL=1`, which would turn this off.

**A crash while loading** (`crates/victory-loader/src/console_insn.rs`): `0xc000001d` at a
console-only instruction, about once in 25 starts. Such an instruction is replaced at its first
fault; a second thread that had faulted on the old bytes reached the handler after the
replacement and its fault went unhandled. It now continues. This is not specific to 8 GB.

**PlayStation pads** (`crates/victory-hle/src/modules/gameinput/playstation.rs`,
`crates/victory-game/src/prompts.rs`): PlayStation button pictures in the title's prompts when a
PlayStation pad is the pad read (`VICTORY_PROMPTS=playstation` or `keys` overrules); the
DualSense's adaptive triggers (`VICTORY_DUALSENSE_TRIGGERS`, `VICTORY_DUALSENSE_TRIGGER_PROFILE`,
`VICTORY_DUALSENSE_TRIGGER_FEEL`); `VICTORY_PAD_HOLDS_CURSOR=1` keeps the cursor inside the
window and hidden while a pad is played with.

**Diagnostics** (diag build): `VICTORY_SHADER_NAMES=1`, `VICTORY_DISPATCH_GROUPS=1`,
`VICTORY_DISPATCH_SHOW=<hash>`.

## Running it

```powershell
.\scripts\play-8gb.ps1 -Exe 'D:\dump\game_scarlett_master.exe'
```

`-FrameGen` adds DLSS frame generation, `-Preload` makes every shader first (about six minutes
after an update), `-SeriesX` is the full profile, which does not fit 8 GB (about 9 frames a second at a 4K output). Upstream's own
launchers work as before.

## Join in

This fork is one person and one PC so far, and it is looking for a team. If the title on a card
with little video memory interests you, you are welcome, whatever you can bring:

- **A card to test on.** 8 GB cards of any make (RTX 3060 Ti, 3070, 4060, 4060 Ti, 5060; RX 6600,
  7600; Arc), and 6 GB or 10 GB ones to see where the 8 GB policy should begin and end. Say which
  card, which profile, the frames a second and attach the play log (the README says where it is).
- **Code.** Rust, Direct3D 12, shader translation. The open questions are in the section below;
  pull requests are read, built and measured on the 4060 before they are merged.
- **Measuring.** A second PC running the same save and route makes every number here worth more.

Write in this repository's **Discussions** to say hello or ask, and in **Issues** for a fault.
Never post game files or links to them: they are deleted, as upstream does.

## What is not solved

The city stays under 20 frames a second on this card. The card is the limit (97 % busy; the
frame is the time inside the lists), the processor is not. What was tried and measured as noise
on this PC: whole-program optimisation, narrower barrier waits, levels on demand, borderless full
screen, headroom under the budget, direct alias copies.
