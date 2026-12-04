# VIctory, fork de Lessg

Un fork de [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA)
pour les PC avec **16 Go de RAM et une carte NVIDIA de 12 Go**. Les changements ci-dessous ont été
écrits avec Claude Code et mesurés sur un seul PC : RTX 5070 12 Go, 16 Go de RAM, profil Series S.

**Ce dépôt et ses releases ne contiennent aucun fichier du jeu.** Il faut votre propre dump.

## Ce qui a été fait

### Moins de gels
- **Préchargement des pipelines** : `victory warm` prépare aussi la variante de chaque pipeline que
  le jeu utilise avec un masque d'échantillons (`VICTORY_WARM_MASKED=1`). Ces variantes étaient
  compilées en pleine partie, jusqu'à 8,8 s chacune. Sur deux parcours de test après le
  préchargement : 1 puis 16 pipelines compilés en jeu, aucune attente de 20 ms ou plus.
- L'enregistrement des pipelines sur le disque ne bloque plus l'image en cours.

### Textures
- **Petites textures regroupées** (`VICTORY_POOL_SMALL=1`, réglage existant du projet) : une texture
  arrive en 2 à 6 images au lieu de 190 à 290.
- **Textures inutilisées relâchées** quand la limite fixée par le joueur se remplit
  (`VICTORY_SAMPLED_EVICT=1`) : avant, les nouvelles étaient refusées et restaient floues.

### Mémoire
- **Mémoire du jeu prise morceau par morceau** (`VICTORY_LAZY_COMMIT_MB=64`) : environ 1,5 Go
  réservés au lieu de 3.
- **Données du jeu remises sur la carte** après le chargement (`VICTORY_WINDOWS_REHOME=1`) : 0,4 à
  0,5 Go ne restent plus bloqués en RAM.
- **Listes de commandes** : elles partagent leurs gros blocs de mémoire au lieu de garder chacune le
  sien.
- Bilan : la mémoire *réservée* passe d'environ 18 à 16 Go. La RAM *vraiment prise* baisse moins,
  d'environ 0,6 Go.

### Panneau de mesures (F3)
- Nouveau panneau : graphique des images, barres par cœur du processeur, RAM et VRAM. Sa ligne RAM
  montre la RAM vraiment prise.

## Ce qui n'est pas réglé
- **60 images/s calculées ne sont pas atteintes.** Le jeu en calcule environ 30, et la génération
  d'images DLSS en affiche 60. Le frein est le processeur.
- Des saccades restent, surtout quand la caméra tourne vite.
- Des textures deviennent parfois blanches un instant. La cause n'est pas prouvée.
- Le ray tracing est coupé dans ces réglages : la lumière des intérieurs est estimée.
- Testé sur un seul PC. Les autres cartes n'ont pas été essayées.

## Lancer

1. Téléchargez `victory.exe` depuis les
   [releases](https://github.com/Lessg34/VIctory-nvidia-diff/releases/latest) et mettez-le dans le
   dossier de votre dump, à côté de `game_scarlett_master.exe`.
2. La plupart des réglages ci-dessus sont **coupés par défaut**. Pour les activer, créez un fichier
   `Jouer.cmd` dans ce dossier avec :

```bat
@echo off
cd /d "%~dp0"
set MIMALLOC_PAGE_COMMIT_ON_DEMAND=1
set MIMALLOC_PURGE_DELAY=0
start "" victory.exe play game_scarlett_master.exe --series-s --dlss performance --fps 30 ^
 --set VICTORY_TEXTURE_POOL=small --set VICTORY_CARD_BUFFERS_FIRST=1 --set VICTORY_WINDOW_GROW=1 ^
 --set VICTORY_POOL_SMALL=1 --set VICTORY_BURY_LAG=16 --set VICTORY_TEXTURE_BUDGET_MB=3500 ^
 --set VICTORY_CARD_WINDOWS_MB=3072 --set VICTORY_CARD_WINDOWS_PERCENT=95 ^
 --set VICTORY_TRIM_BELOW_MB=4096 --set VICTORY_WAIT_RESIDENT=textures --set VICTORY_CARD_METER=0 ^
 --set VICTORY_LIBRARY_KEEP_MB=384 --set VICTORY_SAMPLED_EVICT=1 ^
 --set VICTORY_SLOT_EVICT_IDLE_MS=20000 --set VICTORY_LAZY_COMMIT_MB=64 ^
 --set VICTORY_WINDOWS_REHOME=1 --set VICTORY_LIST_LAZY=1
```

3. Dans le jeu, **F1** ouvre les réglages (génération d'images comprise) et **F3** le panneau.

Le premier lancement prépare les shaders et prend du temps. En cas de problème :
[docs/troubleshooting.md](docs/troubleshooting.md) (en anglais).

Compiler soi-même : `cargo build --release --locked -p victory`.

## Crédits et licence

L'essentiel du code vient de
[VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA) et de ses contributeurs, avec des
reprises d'autres forks ; leurs commits sont gardés dans l'historique. Même licence que le projet
d'origine : voir [LICENSE](LICENSE).
