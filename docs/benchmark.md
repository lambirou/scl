# Benchmark reproductible (SCL)

Le benchmark intégré joue une route de caméra enregistrée et mesure les images
présentées par le titre. Il vise à comparer deux builds sur la même machine,
avec les mêmes réglages, sans dépendre d'une session de jeu manuelle.

## Préparer une route

1. Placer les routes dans le dossier de données du titre (`benchmark\route-N.txt`)
   ou dans le dossier `benchmark\` livré à côté de `scl.exe`.
2. Fixer l'heure et la météo dans `benchmark\plan.txt` (par défaut : midi et
   `am_sunny`). Un fichier typique :

   ```text
   weather am_sunny
   clock 12 0
   ```

3. Vérifier que `settings.ini` et les variables `SCL_*` sont identiques entre
   les deux sessions. Laisser la génération d'images désactivée pour comparer
   les images du titre.

## Lancer une mesure

- Manuellement : `F10` → onglet Benchmark → lancer la route souhaitée.
- En série : définir `SCL_BENCH_RUNS=3` (ou plus) et éventuellement
  `SCL_BENCH_ROUTE=1` pour n'exécuter qu'une route.

Chaque passage ajoute une ligne à `benchmark\results.csv`, écrit
`benchmark\last.txt`, une courbe par seconde dans `benchmark\curves\` et une
copie des réglages dans `benchmark\settings\`.

## Indicateurs

`results.csv` contient les colonnes historiques (`average_fps`, `low_1_fps`,
`low_01_fps`, `median_ms`, `p99_ms`, `route`) et, depuis l'intégration des
métriques SCL, `slow_50` (images ≥ 50 ms), `slow_100` (images ≥ 100 ms) et
`max_ms` (image la plus longue). Les fichiers plus anciens restent lisibles :
les nouvelles colonnes y sont simplement vides.

## Comparer deux builds

```
python tools/benchmark_compare.py --baseline avant\results.csv --candidate apres\results.csv --runs 3
```

Le script prend la médiane des `N` derniers passages par route et affiche
l'écart absolu et relatif de chaque indicateur. Pour une comparaison sur une
seule route, ajouter `--route 1` (valeur exacte de la colonne `route`).

## Protocole conseillé

- Même GPU, pilote, processeur, résolution et `settings.ini`.
- Même route et même `plan.txt` côté baseline et candidat.
- Au moins trois passages par build, à froid pour la première mesure puis
  seulement après stabilisation des caches de shaders.
- Pour une optimisation ciblée, comparer la médiane des trois derniers passages
  et regarder ensemble `average_fps`, `low_1_fps`, `slow_50` et `slow_100`.
- Conserver les fichiers `benchmark\settings\*.ini` avec les résultats pour
  pouvoir vérifier les réglages a posteriori.

## Deux options expérimentales d'ordonnancement

`SCL_ADAPTIVE_PACING` et `SCL_DEFER_TEXTURES_BY_ADDRESS` sont désactivées
par défaut. Les tests ciblés passent, mais aucun chiffre de benchmark n'est
encore disponible pour ces deux options. Le protocole ci-dessous sert à les
mesurer avant toute conclusion.

Quatre configurations sont comparées sur la route 1, génération d'images
désactivée dans toutes les séries.

| Série | `SCL_ADAPTIVE_PACING` | `SCL_DEFER_TEXTURES_BY_ADDRESS` |
|---|---|---|
| Base | désactivée | désactivée |
| Cadence adaptative seule | `1` | désactivée |
| Report textures seul | désactivée | `1` |
| Les deux options | `1` | `1` |

Pour chaque série, relancer le processus avec seulement la ou les variables
de la série en plus. Les deux commutateurs sont lus une fois au démarrage,
donc un changement en cours de session n'est pas pris en compte. Les autres
réglages, `settings.ini`, route et `plan.txt` restent inchangés.

Pour chaque série, exécuter quatre passages sur la route 1 avec
`SCL_BENCH_ROUTE=1` et `SCL_BENCH_RUNS=4`. Le premier passage sert de chauffe
et est écarté. La comparaison porte sur la médiane des trois passages
restants, avec le même ordre de lecture que pour les autres comparaisons,
`average_fps`, `low_1_fps`, `slow_50` et `slow_100`, sans en tirer de
promesse avant d'avoir les mesures.

## Bilan du 21 décembre 2026

RX 9060 XT, pilote 32.0.32031.5009, i5-12600KF, 2560x1440, FSR Ultra Quality,
Anti-Lag 2, plafond 60, génération d'images désactivée, route 1, même build
Release pour les cinq séries. Quatre passages par série, le premier écarté
comme chauffe, médiane des trois autres. Arrêt forcé du banc après l'écriture
des quatre passages de chaque série.

| Série | FPS moyen | 1 % low | P99 ms | Images ≥ 50 ms |
|---|---:|---:|---:|---:|
| Base | 26,26 | 18,35 | 52,010 | 32 |
| Cadence adaptative seule | 29,18 | 20,95 | 45,469 | 2 |
| Report textures seul | 29,20 | 20,57 | 46,634 | 4 |
| Les deux options | 28,34 | 20,76 | 45,964 | 4 |
| Base 2, contrôle final | 28,91 | 19,58 | 47,495 | 8 |

Lecture prudente. La référence de départ n'est pas stable, avec 26,26 puis
28,91 en moyenne sur les deux passages de contrôle. Par rapport au dernier
contrôle, le cadencement seul ressort à +0,93 % en moyenne, +7 % sur le
1 % low et -4,27 % sur le P99. Le thread de textures est actif, mais aucune
trace du premier blocage n'apparaît dans le journal, donc aucun gain ne peut
lui être attribué à partir de cette série. Les deux options restent
désactivées par défaut.
