# PeaceEmu-GB

**Backend d'émulation Game Boy Advance destiné à PeaceEmu et à GhostEngine.**

Le moteur est fondé sur [RustBoyAdvance-NG](https://github.com/michelhe/rustboyadvance-ng), importé depuis le commit `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`. Le cœur upstream constitue la base technique ; ce dépôt n'est pas une réécriture indépendante de l'émulateur.

## Structure du dépôt

- `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` : workspace Rust et configuration de compilation à la racine.
- `PeaceEmu-GB/core/` : cœur GBA, cartouches, mémoire, DMA, GPU/PPU, audio, ordonnancement et debugger.
- `PeaceEmu-GB/arm7tdmi/` : CPU ARM7TDMI, instructions ARM/Thumb, registres et accès mémoire.
- `PeaceEmu-GB/utils/` : utilitaires partagés.
- `.github/workflows/` : compilation et tests automatisés.
- `LICENSE` : licence du matériel original PeaceEmu.
- `PeaceEmu-GB/LICENSE` : licence MIT conservée pour le code RustBoyAdvance-NG importé.
- `UPSTREAM.md` et `THIRD_PARTY_NOTICES.md` : provenance, périmètre importé et attributions.

Les manifests `Cargo.toml` situés dans les trois crates restent à leur place : chacun décrit les dépendances et caractéristiques de compilation de sa crate. Seul le manifest du workspace est à la racine.

## Ce qui a été repris

Depuis RustBoyAdvance-NG, nous avons conservé les composants techniques qui constituent le moteur d'émulation :

- **ARM7TDMI** : exécution des instructions ARM et Thumb, registres, exceptions et bus mémoire.
- **Core GBA** : machine, mémoire, cartouches, sauvegardes EEPROM/Flash, RTC et DMA.
- **GPU/PPU** : émulation des couches graphiques, registres vidéo, modes bitmap/tile, composition et génération des données de frame.
- **Audio et timing** : composants d'émulation audio et ordonnanceur de cycles/événements.
- **Debugger et GDB** : infrastructure de débogage présente dans le cœur.
- **Utils** : utilitaires partagés par les crates.

Le GPU/PPU interne est indispensable pour émuler la console. Il reste dans le backend même si **GhostEngine gère la présentation graphique finale**. Les frontends graphiques upstream ne sont donc pas nécessaires.

## Ce qui a été retiré de l'import

Nous avons volontairement exclu les éléments qui ne font pas partie du backend embarqué dans PeaceEmu :

- frontends SDL2 et minifb ;
- frontend WebAssembly ;
- intégration Libretro ;
- frontend terminal ;
- application Android/JNI et projet Android Studio ;
- démonstration FPS et applications de bureau ;
- captures d'écran, icônes et ressources graphiques des applications ;
- sous-modules externes et bases de contrôleurs propres aux frontends ;
- BIOS et ROMs binaires fournis avec le dépôt upstream, y compris les ROMs de benchmark ;
- fixtures de tests GBA externes dépendant du sous-module `external/gba-tests`.

Nous avons également retiré du workspace les exemples et dépendances qui ne servaient qu'à ces applications, ainsi que la cible de benchmark Criterion liée aux ROMs retirées. Le module de tests `gba_tests` dépendant de ces ressources externes n'est pas activé. Les tests unitaires présents dans le code source ont été conservés.

Le détail de l'import et des adaptations est documenté dans [UPSTREAM.md](UPSTREAM.md). Aucune ROM commerciale ni image BIOS propriétaire n'est distribuée.

## Compilation et tests

Prérequis : Rust stable (Rust 1.88 ou plus récent).

Depuis la racine :

```sh
cargo check --workspace
cargo test --workspace
cargo check -p rustboyadvance-core --features debugger
```

GitHub Actions exécute ces vérifications automatiquement.

## Intégration GhostEngine

GhostEngine est le frontend de production prévu. Ce dépôt fournit le backend d'émulation et ses données de frame ; il ne réintroduit pas les interfaces utilisateur upstream. Une API/adaptateur appartenant à PeaceEmu sera défini pour exposer proprement le chargement de ROM, le cycle d'émulation, l'audio, les entrées, les sauvegardes et les frames à GhostEngine.

## Licences

Le code importé conserve son attribution et sa licence MIT dans `PeaceEmu-GB/LICENSE`. La licence à la racine concerne le matériel original PeaceEmu. Les licences des dépendances Rust et des éventuels composants tiers doivent être auditées séparément ; voir [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
