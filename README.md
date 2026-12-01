# remesh

Outil en ligne de commande, écrit en Rust, qui **remaille des scans 3D en quads**
(quad remesh) pour les utiliser ensuite dans Blender.

- Entrée : `.obj`, `.glb` / `.gltf` (y compris Draco et les fichiers Sketchfab), `.fbx`
- Sortie : `.obj`, `.fbx` ou `.glb`
- **Textures** : la couleur du scan (texture, matériaux ou couleurs de sommets) est transférée
  sur le nouveau maillage, avec de nouvelles UV et une carte de normales pour les petits détails
- **Densité adaptative** (option) : petits quads dans les zones anguleuses ou très courbées,
  grands quads sur les zones plates, pour le même nombre de faces
- **Ombrage** au choix : Auto (lisse avec arêtes vives), Lisse ou Net, gardé à l'export
- 100 % de quads par défaut, maillage fermé et propre (pas d'arêtes non-manifold)
- Rapide : environ 1 s pour un scan de 100 000 triangles, environ 13 s pour 1,6 million (4 cœurs)
- Deux façons de l'utiliser : une **interface graphique** (`remesh-gui`) ou la **ligne de commande** (`remesh`)

![interface](docs/interface.png)

| Armadillo (100 k triangles → 5 400 quads, 0,9 s) |
|---|
| ![armadillo](docs/armadillo.png) |

| Textures : scan d'origine (5 900 triangles) · résultat FBX (3 900 quads) dans Blender · texture générée |
|---|
| ![textures](docs/textures.png) |

| Densité uniforme (à gauche) et adaptative, intensité 1 (à droite) : même nombre de faces, plus de détail aux mains et aux pieds |
|---|
| ![adaptatif](docs/adaptatif.png) |

| Lapin de Stanford abîmé exprès : bruit, triangles en vrac, faces retournées, doublons, débris (0,8 s) |
|---|
| ![lapin](docs/lapin-bruite.png) |

## Installation

**Option 1 : télécharger le programme tout fait.** Dans l'onglet *Actions* du dépôt GitHub,
ouvre le dernier build réussi et télécharge `remesh-windows`, `remesh-macos` ou `remesh-linux`.
Chaque archive contient les deux programmes : `remesh-gui` (interface) et `remesh` (ligne de commande).
Sous macOS, au premier lancement : clic droit sur le programme > *Ouvrir* (il n'est pas signé).

**Option 2 : compiler toi-même.** Installe Rust depuis <https://rustup.rs>, puis dans ce dossier :

```sh
cargo build --release
```

Les programmes se trouvent ensuite dans `target/release/` : `remesh-gui` et `remesh`
(`.exe` sous Windows). Pour ne compiler que la ligne de commande :
`cargo build --release --no-default-features`.

## Interface graphique

Lance `remesh-gui` (double-clic), ou `remesh-gui mon_scan.glb` pour ouvrir directement un fichier.

1. **Ouvrir** un scan, ou le glisser dans la fenêtre.
2. Régler le **nombre de faces** (curseur ou raccourcis 1 k / 5 k / 20 k / 50 k) et le type de faces.
   Cocher **Densité adaptative** pour des quads plus petits dans les zones détaillées, et régler
   son **intensité**. Section **Ombrage** : Auto, Lisse ou Net (change tout de suite l'aperçu,
   sans remailler).
3. Section **Textures** : si le scan a des couleurs, elles seront transférées (taille 1K, 2K ou 4K,
   carte de normales en option). Décocher pour ne garder que la forme.
4. Cliquer sur **Remailler** (Ctrl+Entrée). Le calcul tourne en arrière-plan.
5. Comparer avec les boutons **Original / Résultat** en haut de la vue 3D (bouton **Couleurs**
   pour afficher ou masquer la texture).
6. **Exporter** (Ctrl+E) en OBJ, FBX ou GLB.

Dans la vue 3D, comme dans Blender : glisser pour tourner, clic droit (ou Maj + glisser) pour
déplacer, molette pour zoomer, double-clic pour recentrer.

## Ligne de commande

```sh
# Le plus simple : environ 5 000 quads, résultat dans mon_scan_remesh.fbx
# (ou .obj si le scan n'a pas de couleur), textures PNG à côté
remesh mon_scan.glb

# Choisir le nombre de faces et le fichier de sortie
remesh mon_scan.fbx -f 20000 -o propre.obj
```

Puis dans Blender : *Fichier > Importer > Wavefront (.obj)* (ou *FBX*).

### Options utiles

| Option | Effet | Défaut |
|---|---|---|
| `-f, --faces N` | Nombre de faces visé (approximatif, souvent 5 à 15 % en dessous) | 5000 |
| `-o, --output F` | Fichier de sortie (`.obj`, `.fbx`, `.glb`) | `<entrée>_remesh.fbx` avec textures, sinon `.obj` |
| `--texture-size N` | Taille de la texture générée, en pixels | 2048 |
| `--no-textures` | Ne transfère pas la couleur : forme seulement | non |
| `--no-normal-map` | Pas de carte de normales | non |
| `-a, --adaptive X` | Densité adaptative, de 0 (uniforme) à 1 (forte). Essayer 0.5 | 0 |
| `--shading S` | Ombrage : `auto` (lisse, arêtes vives gardées), `smooth` (lisse) ou `flat` (net) | auto |
| `--auto-angle A` | Angle en degrés au-delà duquel une arête reste vive (avec `auto`) | 30 |
| `--quad-dominant` | Faces plus grandes avec quelques triangles, au lieu de 100 % de quads | non |
| `--normal-smoothing N` | Lissage des normales avant calcul. À augmenter si le scan est très bruité | 3 |
| `--relax N` | Passes de lissage des quads, avec recollage sur le scan | 5 |
| `--iterations N` | Qualité des champs (plus = un peu plus lent) | 8 |
| `--min-component X` | Supprime les morceaux isolés plus petits que X (fraction du maillage) | 0.01 |
| `--weld X` | Distance de fusion des sommets en double (fraction de la taille) | 1e-6 |
| `--no-clean` | Désactive le nettoyage | non |
| `--seed N` | Graine aléatoire : une autre graine donne une variante du maillage | 1 |
| `-j N` | Nombre de threads (0 = tous) | 0 |

### Quel format de sortie choisir ?

- **FBX** : le meilleur choix avec des textures. Quads conservés, et dans Blender la couleur et
  la carte de normales sont branchées toutes seules dans le matériau. Les textures sont des
  fichiers PNG à côté du `.fbx` (`<nom>_color.png`, `<nom>_normal.png`) : garde-les ensemble.
- **OBJ** : le meilleur choix sans textures. Quads conservés. Avec textures, la couleur est
  branchée toute seule (fichier `.mtl` + PNG). La carte de normales est écrite mais pas branchée,
  car l'import OBJ de Blender la lirait comme une couleur et fausserait l'éclairage. Pour la
  brancher : nœud *Image Texture* en *Non-Color* > nœud *Normal Map* > entrée *Normal*.
- **GLB** : un seul fichier avec les textures dedans, idéal pour le web ou Sketchfab. Mais le
  glTF ne stocke que des triangles : chaque quad est coupé en deux. Dans Blender,
  *Mode Édition > Tout sélectionner > Face > Triangles en quadrilatères* (Alt+J) refait les quads.

## Comment ça marche (version simple)

1. **Nettoyage** : fusion des sommets en double, suppression des triangles plats et en double,
   correction des arêtes partagées par plus de 2 faces (« non-manifold »), remise des faces dans
   le même sens, suppression des petits débris flottants.
2. **Raffinement** : les arêtes trop longues par rapport à la taille de quad voulue sont coupées.
3. **Champ d'orientation** : en chaque point de la surface, on choisit une « croix » (deux
   directions à angle droit). On lisse ces croix pour qu'elles suivent la forme de l'objet.
   Ce sont les directions des futures lignes de quads.
4. **Champ de position** : en chaque point, on pose une petite grille alignée sur la croix,
   avec un pas égal à la taille des quads. On lisse pour que les grilles voisines se raccordent.
5. **Extraction** : les points qui tombent sur le même nœud de grille deviennent un seul
   sommet, et deux nœuds voisins sont reliés par une arête. On lit les faces de ce graphe, on
   bouche les petits trous dus au calcul (pas les vrais trous du scan) et on découpe en quads.
   Avec la **densité adaptative**, la taille de la grille change d'un point à l'autre : on
   mesure à quelle vitesse la surface tourne (angle entre les normales voisines), à l'échelle des
   quads. Plus elle tourne, plus la grille est petite. La taille varie doucement (sinon les quads
   ne se raccordent pas) et le total de faces reste celui demandé.
6. **Finition** : quelques passes de lissage, et chaque sommet est recollé sur la surface
   d'origine.
7. **Textures** (si le scan a des couleurs) : le nouveau maillage est découpé en îlots presque
   plats, dépliés à plat et rangés dans une image carrée (de nouvelles UV, comme le
   *Smart UV Project* de Blender). Puis, pour chaque pixel de la nouvelle image, on cherche le
   point le plus proche sur le scan d'origine et on y lit sa couleur (*bake*). La carte de normales
   garde l'aspect des petits reliefs perdus au remaillage. Pour éviter les bandes (*banding*) sur
   les dégradés lents, la couleur est tramée (bruit d'environ 1/255, invisible) et la carte de
   normales est enregistrée en PNG 16 bits.

Les étapes 3 et 4 reprennent la méthode d'*Instant Meshes* (Jakob, Tarini, Panozzo,
Sorkine-Hornung, 2015). Elles sont calculées sur une hiérarchie de maillages, du plus grossier
au plus fin, et en parallèle sur tous les cœurs. C'est ce qui rend l'outil rapide.

## Limites connues

- Les arêtes vives (objets mécaniques) ne sont pas encore suivies en priorité.
- Seule la couleur de base est transférée (pas la rugosité, le métal, etc.), et les UV
  automatiques ont des coutures entre îlots : c'est fait pour un scan, pas pour peindre à la main.
- Une texture 4K sur un scan d'un million de triangles prend environ 15 s de plus.
- Les GLB compressés avec meshopt ne sont pas lus (ceux en Draco, oui) : il faut les ré-exporter sans compression.
- Le nombre de faces est approximatif, surtout sur un scan très bruité.

## Développement

```sh
cargo test --release    # tests automatiques
cargo clippy            # vérifications du code
```

Pour tester l'interface sans écran (Linux) : `REMESH_GUI_SCREENSHOT=capture.ppm xvfb-run remesh-gui scan.obj`
ouvre le fichier, remaille, enregistre une capture puis ferme la fenêtre.

Organisation du code (`src/`) :

| Fichier | Rôle |
|---|---|
| `main.rs` | Ligne de commande |
| `gui/` | Interface graphique (egui) et vue 3D (OpenGL) |
| `lib.rs` | Enchaînement des étapes et tests |
| `clean.rs` | Nettoyage et raffinement |
| `field.rs` | Hiérarchie, champs d'orientation et de position |
| `extract.rs` | Construction des quads |
| `project.rs` | Lissage et recollage sur la surface |
| `uv.rs` | Dépliage UV automatique du résultat |
| `bake.rs` | Transfert de la couleur et carte de normales |
| `texture.rs` | Lecture, échantillonnage et écriture des images |
| `io/` | Lecture et écriture OBJ, glTF/GLB, FBX |
