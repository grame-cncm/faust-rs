---
title: "Traitement FFT par trames dans faust-rs : neuf éléments manquants"
date: 2026-10-14
---

# Traitement FFT par trames dans faust-rs : neuf éléments manquants

Date : 2026-10-14

Statut : **analyse et plan ; rien de ce qui est décrit ici n'est
implémenté.** Version anglaise :
[fft-processing-gaps-analysis-2026-10-14-en.md](fft-processing-gaps-analysis-2026-10-14-en.md)
(même contenu ; garder les deux versions synchronisées).

Cette note recense ce qui manque pour que le traitement FFT de faust-rs serve
au-delà des démonstrations, maintenant que le harnais de trames, la paire de
FFT et les outils spectraux existent. Elle liste neuf manques, avec pour chacun
la preuve (une mesure ou le code), l'impact, les options, et les livrables avec
leurs critères de réussite. Elle se termine par un ordre proposé.

## 1. Point de départ

Ce qui existe sur la branche `serializeout-spec` (2026-10-14) :

| Élément | Où | État |
|---|---|---|
| Harnais de trames `serialize_in` → `ondemand` → `serialize_out` | `libraries/interleave.lib` | latence N − 1, tous les backends ; `serialize_out` est la primitive `serializeout` depuis `fcfec6fe` (3133 → 6,2 ns/échantillon à N = 1024) |
| Paire de FFT réelle en demi-spectre | `libraries/spectral.lib` (`sp.rfft`, `sp.irfft`) | Faust pur, sur `an.fft`/`an.ifft` |
| FFT externe | `nffunction` (`6c21b9c0`), adaptateur `tests/corpus/nffunction/nffft.h` | backends C et C++ seulement |
| Forme polaire, STFT | `sp.polar`, `sp.cart`, `sp.topolar`, `sp.tocart`, `sp.polarfx`, `sp.stft`, `sp.stft2` | Hann/Hann, pas N/4 |
| Exemples | `tests/corpus/spectral_*_1024.dsp`, `nffunction_*_1024.dsp`, `ondemand_fft_*`, `ondemand_stft_*` | six effets polaires mesurés |
| Guide | [`docs/interleave-fft-guide-fr.md`](../docs/interleave-fft-guide-fr.md) | modèle, disposition, effets, référence |

Les mesures ci-dessous ont été faites sur cette branche avec `faustprobe`
(release, `--double` sauf mention contraire), Apple M5, une seule machine.
Elles sont indicatives.

## 2. Les neuf manques

### 2.1 Le pic de calcul à chaque trame (bloquant pour le temps réel)

**Constat.** Tout le travail d'une trame (fenêtre, FFT, effet, FFT inverse,
fenêtre) s'exécute dans le bloc gardé d'un seul tick : rien n'en est fait
pendant les `hop − 1` autres ticks. Mesuré sur `spectral_freeze_1024.dsp`
(N = 1024, pas 256, blocs de 64 échantillons, 48 kHz) : **77 fois plus rapide
que le temps réel en moyenne, mais le bloc qui contient la FFT d'une trame
consomme 59 % de son budget temps réel**.

**Impact.** La moyenne dit « bon marché », le pire bloc dit « une instance de
plus, N = 2048 ou des blocs de 32 échantillons, et l'audio décroche ». Un hôte
audio vit au rythme du pire bloc, pas de la moyenne. C'est le manque qui sépare
les outils actuels d'un usage en direct.

**Options.**

1. *Étalement des étages, dans la bibliothèque.* Découper la transformée en
   ses log₂ N étages de papillons et exécuter chacun dans son propre bloc
   `ondemand`, déclenché aux ticks qui suivent le tick de trame (horloges de
   phases `hop − 1`, `hop`, `hop + 1`, …). Chaque étage lit les sorties
   maintenues du précédent. L'effet et la FFT inverse sont étalés de la même
   façon. Coût : la latence augmente du nombre d'étages (environ
   2·log₂ N + 1 ticks), et chaque frontière d'étage maintient N valeurs
   complexes. Aucun changement du compilateur, mais seule la FFT en Faust pur
   se découpe ainsi, pas un appel `nffunction`.
2. *Découpage de l'effet par bins.* Exécuter l'effet sur une tranche des bins
   à chaque tick. Utile seulement quand l'effet domine (conversions polaires à
   grand N), pas la FFT.
3. *Étalement par le compilateur.* Laisser l'ordonnanceur répartir le corps
   d'un `ondemand` sur les ticks qui précèdent son déclenchement suivant,
   quand ses sorties sont consommées avec un retard connu. Générique, valable
   pour `nffunction` seulement si l'appel lui-même est découpé, et c'est un
   changement d'ordonnancement : il relève de la méthode producteur/vérificateur
   ([`lean-rust-certified-porting-plan-2026-07-11-en.md`](lean-rust-certified-porting-plan-2026-07-11-en.md)).
4. *Hors du modèle synchrone.* Confier la trame à un autre thread (l'approche
   habituelle des hôtes de plug-ins). Hors du périmètre du code généré ; noté
   pour être complet.

**Livrables et critères.** D'abord un document de plan (horloges des étages,
budget de latence, maintiens), puis l'option 1 comme variante de `sp.stft` :

- pire bloc de 64 échantillons au plus deux fois le coût moyen d'un bloc, sur
  `spectral_freeze_1024.dsp` à N = 1024 (mesuré avec `faustprobe --time`) ;
- sortie identique à celle du `sp.stft` actuel retardée de la latence
  supplémentaire documentée (bit à bit en double précision) ;
- cette latence supplémentaire indiquée dans la documentation de la
  bibliothèque et dans le guide.

### 2.2 La FFT n'est pas interchangeable dans `sp.stft`

**Constat.** `sp.stft` et `sp.stft2` appellent `sp.rfft`/`sp.irfft`, la paire
en Faust pur. Utiliser la FFT C de `nffunction` oblige à réécrire toute la
chaîne (fenêtres, pas, mise à l'échelle) à la main.

**Impact.** L'intérêt de la disposition commune en demi-spectre, un seul effet
pour les deux FFT, s'arrête à l'enveloppe STFT.

**Option.** `stft_with(N, RFFT, IRFFT, FX)` et `stft2_with(...)`, avec la paire
de FFT en paramètres ; `stft(N, FX) = stft_with(N, rfft(N), irfft(N), FX)`.

**État (2026-10-15) : fait.** `spectral.lib` 0.2.0 a les deux, et `stft` et
`stft2` sont définies dessus. `spectral_lib.rs` fait passer le décalage par
vocodeur de phase et une synthèse croisée par `stft_with`/`stft2_with` avec
une paire de FFT en sommes directes écrite dans le test, et retrouve la sortie
de `stft`/`stft2` à 1e-4 près (une erreur de signe dans l'inverse de cette
paire le fait échouer). Le nouveau
`tests/corpus/nffunction_stft_freqshift_1024.dsp` applique le même décalage
avec la FFT C ; `nffunction.rs` le construit en C++ (portable et vDSP) et
trouve plus de 95 % de la puissance à f + s, moins de 1 % à f − s (un
décalage d'un bin entier le fait échouer). Pas fait : une comparaison
numérique de la version C++ avec le `stft` en Faust pur, qui demanderait
`analyzers.lib` dans le test (la vérification de propriété la remplace).

**Livrables et critères.** Les deux fonctions dans `spectral.lib`, avec
documentation et tests au format de la bibliothèque (`library_docs.rs`) ;
`stft` inchangée bit à bit ; un exemple `nffunction` sur `stft_with`,
construit en C++ (`nffunction.rs`), à moins de 1e-5 du `stft` en Faust pur.
Petit : quelques heures.

### 2.3 `nffunction` reste limitée

**Constat** (entrée DIFF-SRC-006 du registre et section « version 1 » de
[`nffunction-multiple-outputs-proposal-2026-10-08-fr.md`](nffunction-multiple-outputs-proposal-2026-10-08-fr.md)) :

- seuls les backends C et C++ l'émettent ; l'interpréteur, Cranelift, Rust,
  WebAssembly et Julia la refusent. **`faustprobe` (Cranelift) ne peut pas
  exécuter un programme `nffunction`** : l'outil de mesure du projet n'atteint
  pas le chemin de la FFT rapide ;
- le mode vectoriel retombe sur le scalaire ; FAD ne garde la tangente nulle
  exacte que si aucun argument ne dépend d'une graine, RAD la refuse ;
- pas de point d'initialisation : dans `nffft.h`, les plans vDSP sont créés au
  premier appel (`static vDSP_DFT_Setup setup = 0; if (!setup) ...`), ce qui
  est une course de données si deux instances font leur premier appel en même
  temps, et ils ne sont jamais libérés ;
- l'en-tête d'adaptation est dans `tests/corpus/nffunction/`, pour
  N ∈ {256, 1024, 4096} seulement : il n'y a pas d'en-tête livré, ni de
  variante FFTW ou KissFFT ;
- listes homogènes seulement (tout `int` ou tout `float` de chaque côté).

**Impact.** La FFT rapide n'existe que pour les compilations C/C++, ne peut pas
être mesurée avec l'outil du projet, et son adaptateur n'est pas de qualité
production.

**Options.** (a) Prise en charge par l'interpréteur et par Cranelift : l'appel
doit atteindre un symbole natif (Cranelift sait le lier ; l'interpréteur a
besoin d'un registre de fonctions appelables). (b) Un adaptateur livré
(emplacement à décider : `libraries/` ou un répertoire d'architectures) pour
toute puissance de deux, avec des versions portable, vDSP, FFTW et KissFFT et
une initialisation explicite (un point d'appel à `classInit`, l'extension du
cycle de vie du §4.3 de la proposition). (c) FAD à travers l'appel, à partir
d'une dérivée fournie par l'utilisateur (la FFT est linéaire : sa tangente est
la FFT de la tangente).

**Livrables et critères.** Pour chaque option, d'abord une note de conception
(cela touche l'ABI C externe et le contrat de cycle de vie, deux sujets que
`AGENTS.md` §12 réserve à une décision avec l'utilisateur). Pour (a) :
`faustprobe` exécute `nffunction_fft_roundtrip_id_1024.dsp` avec la sortie de
la compilation C++ à 1e-6 près. Pour (b) : un test de sûreté entre threads
(deux instances initialisées en même temps sous ThreadSanitizer).

### 2.4 La FFT réelle en Faust pur calcule une FFT complexe

**Constat.** `sp.rfft(N) = par(i, N, (_, 0)) : an.fft(N) : an.c_select_pos_freqs(N)` :
une FFT complexe de taille N sur un signal de partie imaginaire nulle, puis la
moitié des bins jetée. Mesuré avec `an.fft` à N = 1024 : 40,1 ns/échantillon
pour un aller-retour FFT dans `interleave`, contre 4,0 pour la FFT C ; les six
exemples `spectral_*_1024` compilent en 9 à 23 s.

**Impact.** Environ la moitié des calculs, et du temps de compilation, porte
sur des zéros et sur des bins qui sont jetés. La révision de faustlibraries
compte aussi (mesuré le 2026-10-15, 2.7) : `ecf2fdc2`, figée en CI, construit
`an.c_bit_reverse_shuffle` avec `<:` et `ba.cselector`, de taille quadratique
en N, là où les révisions récentes utilisent un `route` ; à N = 256, le coût
front-end de `spectral_freeze_256.dsp` est environ 20 % plus élevé avec
l'ancienne. La part que le compilateur
élimine déjà (multiplications par les entrées imaginaires nulles) n'est pas
mesurée.

**Option.** L'algorithme classique de FFT réelle : ranger la trame en N/2
valeurs complexes `z[n] = x[2n] + i·x[2n+1]`, calculer une FFT complexe de
taille N/2, puis séparer :
`X[k] = (Z[k] + conj Z[N/2−k])/2 − (i/2)·e^{−2iπk/N}·(Z[k] − conj Z[N/2−k])`
pour k = 0 … N/2, et l'inverse symétriquement. Les deux dans `spectral.lib`,
sur `an.fft(N/2)`.

**Livrables et critères.** D'abord mesurer l'élimination (nombre d'opérations
du code généré pour le `sp.rfft` actuel). Puis la nouvelle paire : sorties à
1e-12 de l'actuelle en double précision (tests de `spectral_lib.rs`
inchangés), et à N = 1024 au moins 1,6× plus rapide à l'exécution et à la
compilation, mesuré. Un cas de `compile-budget-check` (2.7) protège le
résultat.

### 2.5 Pas de convolution rapide

**Constat.** La convolution par une longue réponse impulsionnelle
(réverbération, simulation d'enceinte) est le premier usage de la FFT en
audio, et aucune fonction ne la fournit. Les fixtures
`ondemand_fft_fastconv_016/032.dsp` multiplient le spectre de trames contiguës
par le spectre d'un noyau fixe : une convolution **circulaire** par trame,
comme leur en-tête l'indique, et non la convolution linéaire du flux.

**Impact.** L'utilisateur doit concevoir lui-même l'overlap-add avec zéros de
bourrage, et une réponse longue (des secondes de réverbération) demande un
partitionnement, ce qui est une vraie conception.

**Options.**

1. *Convolution par blocs (overlap-add).* Trames de L nouveaux échantillons
   complétées par des zéros jusqu'à N = 2L, pas L, noyau d'au plus L + 1
   coefficients dont le spectre est une constante de compilation ; c'est
   exprimable aujourd'hui avec `interleave_hop` et une fenêtre qui met à zéro
   la seconde moitié de la trame (guide §9).
2. *Convolution à partitions uniformes.* La réponse découpée en P blocs de L
   échantillons ; une ligne à retard fréquentielle des P derniers spectres
   d'entrée, maintenue dans le domaine des trames (`x'`, `x''`, … ou une
   `rwtable` par bin), et une multiplication-accumulation complexe par bin et
   par trame. Les spectres des partitions sont des constantes quand la réponse
   est écrite dans le programme ; depuis un `soundfile`, il faudrait les
   calculer une fois, dans `instanceConstants`, ce qui reste à vérifier.
3. *Partitions non uniformes*, pour une latence inférieure à la taille de
   bloc (plus tard).

**Livrables et critères.** `sp.fconv(L, h)` (option 1) puis
`sp.pconv(L, P, h)` (option 2) : sortie égale à la convolution directe (somme
`par`/`@`, ou `fi.fir`) à 1e-6 relatif, pour une réponse de 4096 coefficients
à L = 256 ; coût par échantillon mesuré contre la forme directe ; latence
indiquée.

### 2.6 Des outils rigides

**Constat.**

- une seule fenêtre (Hann périodique) ; `sp.stft` fixe le pas à N/4 et la mise
  à l'échelle à 2/3, ce qui n'est juste que pour Hann à l'analyse et à la
  synthèse ;
- `sp.stft2` prend deux flux ; trois ou plus (un mixeur, une synthèse croisée
  multibande) demandent du nouveau code ;
- rien pour **l'analyse seule** : des descripteurs par trame (centroïde
  spectral, flux, roll-off, énergie par bande) vers un bargraph ou un
  contrôle, sans resynthèse ; le mécanisme existe (`fft_framed`,
  `crates/compiler/tests/interleave_fft.rs`), pas la fonction de
  bibliothèque ;
- l'étirement temporel est hors du modèle synchrone (un échantillon en
  entrée, un en sortie) ; les en-têtes des `ondemand_stft_pv_*` le disent.
  Seul un traitement à débit constant (décalage de fréquence, transposition
  par réaffectation des bins) est accessible.

**Options.** Une famille de fenêtres (Hann, racine de Hann, Hamming, Blackman,
Kaiser) et `stft_win(N, HOP, WA, WS, FX)`, dont la mise à l'échelle est
calculée à la compilation à partir de Σ wa·ws sur les copies décalées, la
bibliothèque vérifiant que la somme est constante (COLA) et refusant la paire
sinon ; `stftn(K, N, FX)` pour K flux ; `sp.analyze(N, HOP, F)` qui rend des
valeurs par trame maintenues entre les trames ; une transposition par
vocodeur de phase avec réaffectation des bins.

**Livrables et critères.** Chaque fonction au format de la bibliothèque avec
son entrée `#### Test` ; `stft_win` en Hann/Hann à N/4 identique à `stft` ; la
vérification COLA qui refuse à la compilation une paire non COLA ; un exemple
`analyze` dont le centroïde concorde avec numpy à 1e-6 sur un signal connu.

### 2.7 Les vérifications de qualité ne voient pas le traitement spectral

**Constat.**

- `compile-budget-check` n'a aucun cas FFT. Ses paniers
  (`tests/compile-budget/release-baseline.json`) sont `APF`, `karplus`,
  `cubic_distortion`, `spectral_level`, `reverb_designer` (génération de code)
  et `ja_smoothed_parameter`, `bells`, `parametric_eq`, `reverb_designer`,
  `spectral_level`, `vcf_wah_pedals`, `virtual_analog_oscillators`,
  `dx7_alg5` (front-end) ; `spectral_level` est un banc de filtres, pas une
  FFT. Les programmes à N = 1024 compilent en 9 à 23 s : une régression d'un
  facteur 2 y passerait inaperçue, comme celle de la provenance du 30 juillet
  jusqu'à ce qu'un utilisateur la trouve.
- Aucun programme `interleave.lib`/`spectral.lib` ne figure dans
  `tests/impulse-tests` : les exemples ne sont vérifiés que sur
  l'interpréteur. L'oracle des impulse-tests est le compilateur C++, qui ne
  connaît ni `ondemand` ni `serializeout` : ces programmes demandent des
  références propres à Rust.
- Les tests des bibliothèques tournent à N = 32 avec une DFT directe à la
  place de `analyzers.lib` (les tests ne doivent pas dépendre d'un Faust
  installé). Le vrai chemin `an.fft` n'a été vérifié qu'à la main, avec
  `faustprobe`.

**État (2026-10-15) : fait**, avec une estimation à remplacer.

- `compile-budget-check` : un cas `spectral_freeze` dans les deux paniers et
  dans `REQUIRED_*_CASES`, sur
  `tests/impulse-tests/dsp-spectral/spectral_freeze_256.dsp` (STFT, gel par
  vocodeur de phase en forme polaire, N = 256, sur `an.fft`). Ses unités sont
  une **estimation** : la vérification ne peut pas normaliser sur le Mac de
  l'auteur (calibration sous son plancher), donc le cas y a été mesuré avec
  la version figée de faustlibraries utilisée en CI (`ecf2fdc2`), sur une
  copie où le plancher est abaissé (front-end 463, génération de code 445,
  médiane de trois mesures), puis divisé par le rapport local/CI médian des
  cas comparables déjà enregistrés (0,61, de 0,56 à 0,65) : 759 unités
  front-end, 730 unités de génération de code dans les deux modes (le mode
  vectoriel retombe sur le scalaire). Une vérification sur la copie passe
  (442 unités, plafond 1063). À remplacer par les valeurs observées au
  premier passage en CI.
- Mesurer avec la version figée importait : cette révision construit
  `an.c_bit_reverse_shuffle` avec `<:` et `ba.cselector`, de taille
  quadratique en N, là où la version installée utilise un `route`. Avec la
  version récente, le même cas mesure environ 380 unités locales au lieu de
  463 (voir 2.4).
- impulse-tests : une lane spectrale, `dsp-spectral/` avec neuf programmes
  (les six effets `spectral_*` à N = 256, l'identité `stft`, l'aller-retour
  `rfft`, le décalage de fréquence à N = 16), chacun produisant son propre
  signal de test (deux sinus, sur un bin et entre deux bins, du bruit, plus
  l'impulsion). La référence vient de l'interpréteur faust-rs
  (`Make.ref-rad`, réutilisé avec `dspdir=dsp-spectral`) ;
  `make all-spectral` compare cpp, c, rust, julia, wasm, assemblyscript et
  cranelift, plus cranelift en `--opt-level 0` et `3` contre la référence de
  l'interpréteur en niveau 0 (la parité d'optimisation d'`AGENTS.md`). Les
  neuf programmes concordent sur les neuf lanes à la tolérance par défaut de
  2e-6 ; un échantillon de référence déplacé de 0,001 fait échouer la lane.
  Les références sont générées et ignorées par git, comme `reference-rad/`.
- Le vrai chemin `an.fft` : couvert à la compilation en CI par le cas de
  budget (bibliothèques figées), et à l'exécution par la lane spectrale et
  par `faustprobe`, tous deux en local, avec les vraies bibliothèques. Les
  tests cargo gardent la DFT directe de substitution, qu'impose la règle sur
  le Faust installé ; une substitution radix-2 n'apporterait guère plus que
  la lane.

**Livrables et critères.** Un cas de génération de code et un cas front-end
dans les paniers de compile-budget (un programme `spectral_*` à N = 256 ou
1024, choisi pour un coût en unités de calibration que la vérification sait
distinguer) ; les exemples `spectral_*` dans le harnais impulse-tests sur
chaque backend qui prend en charge `serializeout`, avec des références Rust et
la vérification de parité `opt_level` 0/max demandée par `AGENTS.md` ; une
décision, consignée, sur la façon de couvrir le vrai chemin `an.fft` en CI
(par exemple une FFT radix-2 écrite dans la bibliothèque de substitution des
tests, plus proche de `an.fft` que la DFT directe).

### 2.8 La dérivation inverse s'arrête à la frontière de trame

**Constat.** `rad` ne traverse pas du tout une frontière `ondemand`. Mesuré sur
un programme minimal, `rad((clk, _) : ondemand(*(g)), (g))` :
`FRS-PROP-0001 rad cannot differentiate signal node … (clocked sequencing)`,
« reverse mode across a clock boundary requires the clock-aware tape (roadmap
P8) ». `serializeout` et `nffunction` refusent aussi RAD (DIFF-SRC-005, -006).
Ce qui marche : `rad` entièrement à l'intérieur d'un même domaine (la perte
spectrale par trame de `tests/corpus/ddsp_rad_harmonic_spectral_frame.dsp`),
et `fad` à travers la frontière (FAD phase B, `serializeout` compris), sauf à
travers un `nffunction` dont l'entrée dépend d'une graine.

**Impact.** Ajuster de nombreux paramètres qui agissent au débit audio à
travers une STFT (une perte spectrale dérivable sur un signal resynthétisé,
l'usage DDSP) n'a pas de chemin en mode inverse ; le mode direct coûte une
tangente par paramètre.

**Options.** La feuille de route les prévoit déjà
([`ondemand-vec-fad-interleave-synthesis-2026-07-07-fr.md`](ondemand-vec-fad-interleave-synthesis-2026-07-07-fr.md)
P8/P9) : le tape général conscient des horloges (P8), ou d'abord la
transposition LPTV de la STFT à pas constant (P9), qui couvre `sp.stft` parce
que son horloge est périodique et ne dépend pas des graines. L'adjoint de
`serializeout` est une collecte (DIFF-SRC-005).

**Livrables et critères.** Relève de P8/P9 ; pour ce chantier : un gradient
`rad` d'un gain à travers `sp.stft` égal au gradient `fad` à 1e-9 et qui passe
`faustprobe --fd-check` ; un exemple de perte STFT.

### 2.9 Des fixtures sur le spectre complet qui cassent la symétrie conjuguée

**Constat.** `tests/corpus/ondemand_stft_pv_freqshift_016.dsp` applique un
décalage de fréquence par vocodeur de phase aux N bins de `an.fft`, y compris
ceux au-dessus de N/2, comme s'il s'agissait de fréquences positives. C'est le
cas ambigu du guide (§8.2) : garder la partie réelle après l'inverse remplace
chaque bin par sa partie symétrique, et le décalage devient une modulation
d'amplitude. Son en-tête le présente comme un « single-sideband frequency
shift ». Mesuré :

| Programme (sinus en entrée) | Puissance autour de f − s | autour de f | autour de f + s |
|---|---:|---:|---:|
| la fixture, N = 16, 4 kHz en entrée, s = 1 kHz, 16 kHz | 50 % | 0 % | 50 % |
| même effet sur le spectre complet, N = 256, Hann/Hann pas N/4, 3 kHz en entrée, s = 50 Hz | 50 % | 0 % | 50 % |
| même effet sur le demi-spectre (`sp.polarfx`), mêmes réglages | 0 % | 0 % | **100 %** |

La fixture est donc un **modulateur en anneau**, et non un décaleur de
fréquence. Sa vérification, « entrée DC → son pur à la fréquence de
décalage », ne peut pas distinguer les deux (au DC, les deux donnent un son à
s). Un second problème se cache derrière : son décalage vaut un bin entier
(SR/16 à N = 16), ce qu'un vocodeur de phase ne peut pas produire par la phase
seule ; la version demi-spectre de la fixture avec ce réglage donne aussi
50/50. `ondemand_stft_pv_identity_016.dsp` est correcte par chance : l'avance
mesurée d'un bin miroir est l'opposée de celle de son partenaire modulo 2π, si
bien que le spectre complet reste symétrique. Les fixtures `robot` sont
correctes aussi (réelles et symétriques).

**État (2026-10-15) : corrigé.** La fixture tourne désormais sur `sp.stft` et
`sp.polarfx` avec un décalage d'un huitième de bin : un sinus à 4000 Hz à
16 kHz ressort à 4125 Hz avec 100,00 % de la puissance, et un sinus à 3700 Hz,
entre deux bins, à 3825 Hz. `spectral_lib.rs`
(`the_pv_freqshift_fixture_shifts_single_sideband`) le vérifie et mesure la
version sur le spectre complet comme une modulation en anneau ; un décalage
d'un bin entier le fait échouer. La revue des autres fixtures reste ouverte.

**Livrables et critères.** Réécrire la fixture sur `sp.polarfx` (demi-spectre)
avec un décalage inférieur à la largeur d'un bin, et corriger son en-tête ; un
test qui distingue un décalage de fréquence d'une modulation en anneau (moins
de 1 % de la puissance autour de f − s, plus de 95 % autour de f + s) ; une
revue des autres fixtures `ondemand_*` à la recherche d'opérations par bin non
symétriques ; une entrée de journal. Pas d'entrée au registre de
compatibilité (il ne s'agit que de fixtures du corpus).

## 3. Ordre proposé

| Ordre | Manque | Pourquoi d'abord | Taille |
|---|---|---|---|
| 1 | 2.9 fixture modulateur en anneau | une affirmation fausse dans le corpus ; petit, isolé | S |
| 2 | 2.2 `stft_with` | petit, ouvre la FFT C à tous les effets STFT | S |
| 3 | 2.7 cas de budget et impulse-tests | protège tout ce qui suit ; peu coûteux avant les gros changements | S–M |
| 4 | 2.1 pic de calcul | le blocage temps réel ; document de plan d'abord | M–L |
| 5 | 2.4 FFT réelle de taille N/2 | divise par deux exécution et compilation en Faust pur ; mesurée d'abord | M |
| 6 | 2.5 convolution rapide, puis partitionnée | le principal usage de la FFT en audio | M, puis L |
| 7 | 2.6 fenêtres, `stft_win`, `analyze`, `stftn` | largeur, chaque pièce est indépendante | M |
| 8 | 2.3 `nffunction` (interpréteur/Cranelift, adaptateur livré, cycle de vie) | demande des décisions d'ABI et de cycle de vie avec l'utilisateur | L |
| 9 | 2.8 RAD à travers la frontière de trame | relève de la feuille de route P8/P9 | L |

Dépendances : 2.2 avant 2.1 (la STFT étalée réutilise `stft_with`) ; 2.7 avant
2.1, 2.4 et 2.5 (ils changent le coût, la vérification doit le voir) ; 2.4
avant 2.5 si la convolution utilise la FFT en Faust pur.

## 4. Méthode

Chaque manque suit la méthode de phase du projet : un plan avec livrables et
critères avant le code, des tests dans la crate touchée et d'abord dans les
entrées `#### Test` des bibliothèques, une mutation que les nouvelles
vérifications refusent, le guide et le journal mis à jour dans le même
changement. L'option 3 du manque 2.1 (étalement par le compilateur) est un
changement d'ordonnancement et suivrait la voie producteur/vérificateur
indépendant ; l'option 1 (dans la bibliothèque) non.

## 5. Références

- [`docs/interleave-fft-guide-fr.md`](../docs/interleave-fft-guide-fr.md) :
  le modèle par trames, la disposition du spectre, la référence des deux
  bibliothèques.
- [`serializein-serializeout-spec-2026-10-13-en.md`](serializein-serializeout-spec-2026-10-13-en.md) :
  `serializeout`, son coût et ses règles de dérivation.
- [`nffunction-multiple-outputs-proposal-2026-10-08-fr.md`](nffunction-multiple-outputs-proposal-2026-10-08-fr.md) :
  `nffunction`, ABI, cycle de vie, limites de la version 1.
- [`ondemand-vec-fad-interleave-synthesis-2026-07-07-fr.md`](ondemand-vec-fad-interleave-synthesis-2026-07-07-fr.md) :
  domaines d'horloge × dérivation × mode vectoriel, P8/P9.
- [`faust-rs-vs-faust-cpp-differences-en.md`](faust-rs-vs-faust-cpp-differences-en.md) :
  DIFF-SRC-005, DIFF-SRC-006.
- [`compile-time-provenance-regression-analysis-and-plan-2026-07-30-en.md`](compile-time-provenance-regression-analysis-and-plan-2026-07-30-en.md) :
  pourquoi le coût de compilation a besoin d'une vérification.
