# remesh

Outil en ligne de commande, écrit en Rust, qui **remaille des scans 3D en quads**
(quad remesh) pour les utiliser ensuite dans Blender.

- Entrée : `.obj`, `.glb` / `.gltf` (y compris Draco et les fichiers Sketchfab), `.fbx`
- Sortie : `.obj` (conseillé), `.fbx` ou `.glb`
- 100 % de quads par défaut, maillage fermé et propre (pas d'arêtes non-manifold)
- Rapide : environ 1 s pour un scan de 100 000 triangles, environ 13 s pour 1,6 million (4 cœurs)
- Deux façons de l'utiliser : une **interface graphique** (`remesh-gui`) ou la **ligne de commande** (`remesh`)

![interface](docs/interface.png)

| Armadillo (100 k triangles → 5 400 quads, 0,9 s) |
|---|
| ![armadillo](docs/armadillo.png) |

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
3. Cliquer sur **Remailler** (Ctrl+Entrée). Le calcul tourne en arrière-plan.
4. Comparer avec les boutons **Original / Résultat** en haut de la vue 3D.
5. **Exporter** (Ctrl+E) en OBJ, FBX ou GLB.

Dans la vue 3D, comme dans Blender : glisser pour tourner, clic droit (ou Maj + glisser) pour
déplacer, molette pour zoomer, double-clic pour recentrer.

## Ligne de commande

```sh
# Le plus simple : environ 5 000 quads, résultat dans mon_scan_remesh.obj
remesh mon_scan.glb

# Choisir le nombre de faces et le fichier de sortie
remesh mon_scan.fbx -f 20000 -o propre.obj
```

Puis dans Blender : *Fichier > Importer > Wavefront (.obj)* (ou *FBX*).

### Options utiles

| Option | Effet | Défaut |
|---|---|---|
| `-f, --faces N` | Nombre de faces visé (approximatif, souvent 5 à 15 % en dessous) | 5000 |
| `-o, --output F` | Fichier de sortie (`.obj`, `.fbx`, `.glb`) | `<entrée>_remesh.obj` |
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

- **OBJ** : le meilleur choix pour Blender. Les quads sont conservés tels quels.
- **FBX** : quads conservés aussi (FBX binaire 7.4, vérifié avec l'import FBX de Blender 5.3).
  Contient seulement la géométrie, sans matériaux ni UV.
- **GLB** : le glTF ne stocke que des triangles. Chaque quad est coupé en deux. Dans Blender,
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
6. **Finition** : quelques passes de lissage, et chaque sommet est recollé sur la surface
   d'origine.

Les étapes 3 et 4 reprennent la méthode d'*Instant Meshes* (Jakob, Tarini, Panozzo,
Sorkine-Hornung, 2015). Elles sont calculées sur une hiérarchie de maillages, du plus grossier
au plus fin, et en parallèle sur tous les cœurs. C'est ce qui rend l'outil rapide.

## Limites connues

- Les arêtes vives (objets mécaniques) ne sont pas encore suivies en priorité.
- Les UV, couleurs et matériaux du scan ne sont pas transférés : seule la forme est remaillée
  (le *bake* des textures se fait ensuite dans Blender).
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
| `io/` | Lecture et écriture OBJ, glTF/GLB, FBX |
