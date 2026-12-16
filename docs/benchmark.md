# Benchmark reproductible (larp-amd)

Le benchmark intégré joue une route de caméra enregistrée et mesure les images
présentées par le titre. Il vise à comparer deux builds sur la même machine,
avec les mêmes réglages, sans dépendre d'une session de jeu manuelle.

## Préparer une route

1. Placer les routes dans le dossier de données du titre (`benchmark\route-N.txt`)
   ou dans le dossier `benchmark\` livré à côté de `larp.exe`.
2. Fixer l'heure et la météo dans `benchmark\plan.txt` (par défaut : midi et
   `am_sunny`). Un fichier typique :

   ```text
   weather am_sunny
   clock 12 0
   ```

3. Vérifier que `settings.ini` et les variables `LARP_*` sont identiques entre
   les deux sessions. Laisser la génération d'images désactivée pour comparer
   les images du titre.

## Lancer une mesure

- Manuellement : `F10` → onglet Benchmark → lancer la route souhaitée.
- En série : définir `LARP_BENCH_RUNS=3` (ou plus) et éventuellement
  `LARP_BENCH_ROUTE=1` pour n'exécuter qu'une route.

Chaque passage ajoute une ligne à `benchmark\results.csv`, écrit
`benchmark\last.txt`, une courbe par seconde dans `benchmark\curves\` et une
copie des réglages dans `benchmark\settings\`.

## Indicateurs

`results.csv` contient les colonnes historiques (`average_fps`, `low_1_fps`,
`low_01_fps`, `median_ms`, `p99_ms`, `route`) et, depuis l'intégration des
métriques VODKA, `slow_50` (images ≥ 50 ms), `slow_100` (images ≥ 100 ms) et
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
