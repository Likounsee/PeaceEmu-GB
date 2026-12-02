# Import RustBoyAdvance-NG : provenance et périmètre

## Source

- Projet : https://github.com/michelhe/rustboyadvance-ng
- Référence importée : `master`
- Commit exact : `1d7ff23a6adb42d803ebd393c3d27d94e4fea15e`
- Licence : MIT
- Copyright upstream : Copyright (c) 2019 Michel Heily
- Texte de licence conservé : [PeaceEmu-GB/LICENSE](PeaceEmu-GB/LICENSE)

Le code upstream reste attribué à son auteur. PeaceEmu-GB ne revendique pas la paternité de cette implémentation et ne suggère aucun partenariat ou soutien de l'auteur upstream.

## Code conservé

- `PeaceEmu-GB/core/` : cœur GBA, mémoire, cartouches, sauvegardes, DMA, GPU/PPU, audio, timing, debugger et GDB.
- `PeaceEmu-GB/arm7tdmi/` : cœur CPU ARM7TDMI et instructions ARM/Thumb.
- `PeaceEmu-GB/utils/` : utilitaires partagés.

Les fichiers de code des trois crates constituent la base de l'émulation. Ils sont conservés plutôt que remplacés par une nouvelle implémentation sans nécessité.

## Éléments exclus

- Interfaces SDL2 et minifb.
- Frontend WebAssembly.
- Frontend Libretro.
- Frontend terminal.
- Application Android/JNI et projet Android Studio.
- Démonstration FPS et applications autonomes de bureau.
- Captures d'écran, icônes et ressources graphiques liées aux frontends.
- Sous-modules externes et bases de contrôleurs spécifiques aux plateformes.
- BIOS et ROMs binaires upstream, y compris les fichiers de benchmark.
- Fixtures du sous-module `external/gba-tests`, dont les droits de redistribution ne sont pas établis ici.

Ces éléments ne sont pas requis pour intégrer le backend dans GhostEngine ou n'ont pas de droits de redistribution vérifiés.

## Adaptations apportées

- Les trois crates `core`, `arm7tdmi` et `utils` sont conservées dans un workspace déclaré par le `Cargo.toml` à la racine du dépôt.
- Les manifests propres à chaque crate restent dans leurs dossiers.
- La cible de benchmark Criterion liée aux ROMs de benchmark retirées a été supprimée.
- Les exemples et dépendances utilisés uniquement par les frontends/exemples exclus ont été retirés.
- Le module de tests `gba_tests` dépendant de `external/gba-tests` n'est pas activé ; les tests unitaires internes disponibles restent conservés.
- Les configurations de build et le lockfile Cargo sont centralisés à la racine.

Aucune modification fonctionnelle volontaire du CPU, de la mémoire, du GPU/PPU, de l'audio, des cartouches ou du timing n'est revendiquée par le simple import. Les adaptations fonctionnelles ultérieures devront être documentées séparément.

## Frontend cible

GhostEngine gère l'affichage final. Le GPU/PPU du cœur est conservé parce qu'il émule le matériel vidéo de la GBA et produit les données d'image nécessaires. Les frontends upstream, eux, ne sont pas intégrés.

## Licences

La licence MIT upstream est conservée à côté du code importé dans `PeaceEmu-GB/LICENSE`. Elle ne couvre pas automatiquement les BIOS, ROMs, assets ou dépendances ayant une licence distincte. L'audit des licences des dépendances reste un travail séparé.
