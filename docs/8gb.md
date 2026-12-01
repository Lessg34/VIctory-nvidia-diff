# VIctory-8GB: what this fork changes

A fork of [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA),
taken at its release `v2026.11.30.02`, for cards with 8 GB of video memory.
Everything else is that project's work and its README applies unchanged.

**This repository contains no game files, code or assets**, as upstream's does not
([asset-policy.md](asset-policy.md)).

## Measured on one PC

GeForce RTX 4060 8 GB, Core i9-12900K, 32 GB, Windows 11, driver 621.40. The same save and the
same recorded pad route every run: the city at night, on foot. Series S profile, the scene
at 1280x720 brought to 1920x1080 by DLSS Quality (that profile's own size, whatever `--res` says;
the window shows it on a 1440p screen), no frame generation unless said. Until 2026-12-01 this page
called that "1080p shown at 1440p", which it is not.

| Run | Rendered frames a second | The card's memory |
| --- | --- | --- |
| This fork, other programs closed | 18.9 (16.8 to 19.7) | 6.7 of 7.1 GB |
| This fork, a browser and a chat program open | 16.9 (16.5 to 17.8) | 6.6 of 6.9 GB |
| This fork with DLSS frame generation 2x | 16.5 rendered, 33 shown | 6.4 of 7.0 GB |
| This fork, Series X profile | 8.6 | over the budget |

The unchanged upstream release was not measured on this PC on the same day, so that table says
what the fork does, not how much of it is the fork's own.

Since 2026-12-01 textures are no longer cut from pool blocks on an 8 GB card and the title's
buffers get their place on the card before textures do (both below). The same route, five minutes
a run, runs of one night:

| Run | Before | After |
| --- | --- | --- |
| Series S profile, 720p to 1080p by DLSS Quality | 16.7 and 17.7 | 18.2 to 18.4 (four runs) |
| Series X profile, 1440p shown at 4K, DLSS Quality, ray tracing off as the launcher has it (PortWatch Lab's rule) | 4.5 to 5.4 (four runs) | 9.6, 9.6 and 9.8 |

By the Lab's rule the card is still 200 to 550 MB over its budget of 6.9 GB (render targets alone
take 2.7 GB of it), so 8 GB do not hold that profile; the frame is no longer 130 to 170 ms of card
time, though, but about 50. `.\scripts\play-8gb.ps1 -Lab` starts the title that way.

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

**The title's buffers before textures on such a card** (`crates/victory-gpu/src/shadow.rs`
`card_buffers_first`, `VICTORY_CARD_BUFFERS_FIRST` = `0` for the old rule, `1` for any card). A
copy of a title buffer went to the card only while the card's use was under 97 % of its budget,
and one turned down stays in the PC's memory for as long as the title keeps the buffer: every
shader that reads it then reads over the bus. At a 4K output the world's first frame takes the
card to that line while the title is still making its buffers. In one run of seven 320 buffers
(446 MB) were turned down there: 5.7 frames a second with the card under its budget, where the
other runs gave 9 and more with it over. Now only the copies' own cap (18 % of the budget) bounds
them; what goes over the budget is textures, which the sweep lets go of. Four runs of four at 9.6
to 10.4 since.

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
after an update), `-SeriesX` is the full profile, which does not fit 8 GB. `-Lab` is PortWatch
Lab's rule: the Series X profile, 1440p shown at 4K, DLSS Quality, no frame generation (about 9.6
frames a second on the RTX 4060). Upstream's own launchers work as before.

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

The city stays under 20 frames a second on this card. In the Series S profile the frame is now
55 ms: 26 of them preparing the title's lists on the processor, 8 the card, 11 copying back what
shaders wrote; the layer's own work on the processor is the limit there, not the card. By the
Lab's rule it is 103 ms with 51 of them the card: about 4 GB of windows of title memory (vertices,
indices, meshlets) stay in the PC's memory and are read over the bus, since 8 GB do not hold them
beside 2.7 GB of render targets.

Measured as noise or worse on this PC: whole-program optimisation, narrower barrier waits, levels
on demand, borderless full screen, headroom under the budget, direct alias copies,
`VICTORY_RESIDENCY_PRIORITY=1`, `VICTORY_TEXTURE_KEEP_FREE_MB=0`, a lower cap for buffers' copies
(`VICTORY_CARD_BUFFERS_MB=800`: 5.9 where 9 were). `VICTORY_CARD_STEPS_LEARN=1` with
`VICTORY_LATE_FILLS=1` cost a fifth of the frames (14.1 against 17.7). `VICTORY_SUBMIT_SPLIT=1`
with `VICTORY_SWEEP_AHEAD=1` gave 18.6 against 18.2 on average over five pairs of runs, 3 ms less
preparing a frame, with more flicker counted in some of them: left off. A build for processors
with AVX2 (`-C target-cpu=x86-64-v3`) gave 17.4 and 17.6 against 17.9 and 18.7. Windows of title
memory let onto the card whatever its use, as the buffers' copies are, cost a third of the frames
by the Lab's rule (6.0, and 4.9 with 2 GiB of them, against 9.6 to 9.8): the card is over its
budget there and they push out what every frame writes.
