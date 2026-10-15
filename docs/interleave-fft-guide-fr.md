---
title: "Traitement FFT par trames avec interleave.lib et spectral.lib"
author: "Claude Opus 5.5"
date: "2026-10-14"
---

# Traitement FFT par trames dans `faust-rs`

Version anglaise : [interleave-fft-guide-en.md](interleave-fft-guide-en.md)
(même contenu ; garder les deux versions synchronisées en cas de modification).

Ce guide explique comment un programme Faust applique une FFT, un effet
spectral et une FFT inverse une fois par bloc de N échantillons. Deux
bibliothèques du projet se partagent le travail :

- `interleave.lib` (préfixe `il`), le harnais de trames : `serialize_in`, un
  bloc `ondemand` et la primitive `serializeout`. Elle ne contient pas de FFT
  et n'importe rien ;
- `spectral.lib` (préfixe `sp`), construite dessus : la paire de FFT réelle,
  les conversions entre `(re, im)` et module/phase, et des enveloppes STFT.

- La **partie I** s'adresse au programmeur Faust : le modèle de calcul, la
  disposition du spectre, l'écriture d'un effet spectral et les pièges. Elle ne
  suppose aucune connaissance du compilateur.
- La **partie II** est la référence technique : définitions exactes,
  algorithme de `serializeout`, contrat de l'adaptateur FFT et de
  `spectral.lib`, matrice de support et coûts.

Tout ce qui est décrit ici est une extension de `faust-rs`. `ondemand`,
`serializeout` et `nffunction` sont inconnus du compilateur Faust C++ (entrées
DIFF-SRC-005 et DIFF-SRC-006 de
[`faust-rs-vs-faust-cpp-differences-en.md`](../porting/faust-rs-vs-faust-cpp-differences-en.md)).

---

# Partie I — Le modèle de calcul

## 1. Le problème : des blocs dans un langage échantillon par échantillon

Un programme Faust calcule un échantillon de sortie par tick. Une FFT
travaille à une autre échelle : elle prend un bloc (une **trame**) de N
échantillons d'un coup et rend N nombres qui décrivent son spectre. Pour
l'utiliser dans Faust, il faut trois étapes :

1. rassembler les N derniers échantillons en une trame ;
2. exécuter la FFT, l'effet spectral et la FFT inverse **une fois par trame**,
   et non une fois par échantillon ;
3. retransformer la trame traitée en flux, un échantillon par tick.

`interleave.lib` (préfixe `il`) réalise ces trois étapes autour de n'importe
quel opérateur de trame `FX` à N entrées et N sorties :

```faust
il = library("interleave.lib");
process = il.interleave(N, FX);        // FX : N entrées -> N sorties, une fois par trame
```

## 2. La chaîne de traitement

```
1 fil ──serialize_in──► N fils ──FX──► N fils ──serializeout──► 1 fil
(flux)                  (trame)        (trame traitée)          (flux)
                        └── ondemand : une fois par trame ──┘
```

- **`serialize_in`** maintient sur N fils une fenêtre glissante des N derniers
  échantillons.
- **`ondemand`** n'exécute `FX` que lorsqu'une trame est prête. Entre deux
  exécutions, ses sorties gardent leur dernière valeur.
- **`serializeout`** rejoue les N valeurs de la trame traitée, une par tick, et
  additionne les trames qui se chevauchent.

Pour un effet FFT, `FX` comporte lui-même trois étapes. Avec la FFT réelle des
exemples, pour N = 1024 :

```
1024 fils ──rfft──► 1026 fils ──effet──► 1026 fils ──irfft──► 1024 fils
(échantillons)      (spectre)            (spectre modifié)    (échantillons)
```

## 3. Chronologie et latence

Avec `il.interleave(N, FX)`, `FX` s'exécute aux ticks t = N−1, 2N−1, 3N−1, …,
chaque fois que N nouveaux échantillons sont arrivés. Pour N = 1024 :

```
t = 0 … 1023    arrivée des échantillons x(0) … x(1023)
t = 1023        FX s'exécute sur la trame x(0) … x(1023) et rend y0 … y1023
t = 1023        sortie y0      (x(0), traité)
t = 1024        sortie y1
…
t = 2046        sortie y1023
t = 2047        FX s'exécute sur x(1024) … x(2047), et ainsi de suite
```

L'échantillon x(n) ressort au tick n + N − 1. **La latence est de N − 1
échantillons**, quoi que fasse `FX` et quel que soit le pas : 1023
échantillons, soit environ 21 ms à 48 kHz, pour N = 1024. Avec un `FX`
identité, `il.interleave(N, FX)` vaut exactement `@(N-1)`.

## 4. Ce que reçoit `FX`

À un tick d'exécution t, le fil i de la trame contient l'échantillon
x(t − (N−1−i)) :

| fil | contenu à la première exécution (t = 1023) |
|---|---|
| 0 | x(0), le plus ancien |
| 1 | x(1) |
| … | … |
| 1023 | x(1023), le plus récent |

La trame est dans l'**ordre chronologique** : le fil n correspond à l'indice n
de la formule de la FFT. Côté sortie, le fil j de `FX` sort j ticks après
l'exécution.

## 5. Le spectre : bins, parties réelle et imaginaire

### 5.1 Qu'est-ce qu'un bin

Une FFT de taille N transforme N échantillons en N nombres complexes
X[0] … X[N−1], les **bins**. Le bin k représente la fréquence

    f_k = k · SR / N

et possède une partie réelle `re` et une partie imaginaire `im` :

- son **module** sqrt(re² + im²) indique la quantité de cette fréquence
  présente dans la trame ;
- sa **phase** atan2(im, re) indique où commence le cycle de cette fréquence
  dans la trame.

À 48 kHz avec N = 1024, les bins sont espacés de 46,875 Hz : le bin 1 est à
46,9 Hz, le bin 64 à 3 kHz, le bin 512 à 24 kHz (Nyquist). Doubler N divise
par deux l'écart entre bins et double la latence.

### 5.2 Pourquoi seulement N/2 + 1 bins

Pour un signal réel, et l'audio en est toujours un, la moitié haute du spectre
est le miroir de la moitié basse : X[N−k] est le conjugué de X[k], avec la même
partie réelle et la partie imaginaire opposée. Elle n'apporte aucune
information nouvelle, et la **FFT réelle** ne garde donc que les bins
0 … N/2 :

| | en général | N = 1024 |
|---|---|---|
| bins gardés | N/2 + 1 | 513 |
| fils (re + im) | N + 2 | 1026 |

Deux de ces bins sont toujours réels, avec une partie imaginaire nulle :

- **X[0]**, la composante continue (DC), est la somme des échantillons ;
- **X[N/2]**, le bin de Nyquist, est leur somme alternée.

Il reste donc 1026 − 2 = 1024 nombres porteurs d'information, autant que dans
la trame d'entrée. Rien n'est perdu ni ajouté.

### 5.3 La disposition entrelacée

La FFT réelle place chaque bin sur deux fils consécutifs, partie réelle
d'abord :

| fil | contenu |
|---|---|
| 0 | Re X[0] (DC) |
| 1 | Im X[0], toujours 0 |
| 2 | Re X[1] |
| 3 | Im X[1] |
| … | … |
| 2k | Re X[k] |
| 2k + 1 | Im X[k] |
| … | … |
| N | Re X[N/2] (Nyquist) |
| N + 1 | Im X[N/2], toujours 0 |

En Faust, un bin est donc un groupe de deux fils `(re, im)`, et un effet par
bin s'écrit avec un `par` sur les bins :

```faust
effet = par(k, N/2 + 1, f(k));         // f(k) : (re, im) -> (re', im')
```

La FFT réelle inverse reconstruit elle-même la moitié haute en miroir : **sa
sortie est donc toujours réelle**, quoi que l'effet fasse aux bins. Elle ignore
les parties imaginaires du DC et de Nyquist (fils 1 et N + 1).

## 6. Écrire un effet spectral

Un effet par bin prend `(re, im)` et rend `(re', im')` :

| effet | Faust, pour un bin | ce qu'il fait |
|---|---|---|
| gain réel g | `*(g), *(g)` | change le module, garde la phase |
| passe-bas brutal | `*(k <= kc), *(k <= kc)` | supprime les bins au-dessus de kc |
| module seul | `setmag(re, im) = sqrt(re*re + im*im), 0;` | voix de « robot » : phase mise à 0 |
| produit par un spectre fixe H[k] | `mul(hr, hi, re, im) = re*hr - im*hi, re*hi + im*hr;` | filtrage |

Un passe-bas brutal, tiré de
[`nffunction_fft_lowpass_1024.dsp`](../tests/corpus/nffunction_fft_lowpass_1024.dsp) :

```faust
il = library("interleave.lib");
N = 1024;

rfft  = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]),  "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");

kc   = hslider("cutoff bin", 64, 0, N / 2, 1);
mask = par(k, N / 2 + 1, (*(k <= kc), *(k <= kc)));

process = il.interleave(N, rfft : mask : irfft);
```

- `rfft` et `irfft` appellent une fois par trame les fonctions C de l'en-tête
  d'adaptation [`nffft.h`](../tests/corpus/nffunction/nffft.h). `float[N]`
  signifie N fils `float` consécutifs (§15). Pour tous les backends, utiliser
  plutôt `sp.rfft(N)` et `sp.irfft(N)`, avec le même `mask` (§8).
- La coupure en Hz vaut kc · SR / N.
- Un contrôle lu dans `FX` prend effet à la trame suivante.

### 6.1 En module et phase

`(re, im)` convient aux opérations linéaires : un gain, un filtre (un produit
complexe), une somme de spectres. Les effets qui agissent sur le **niveau**
d'un bin, ou sur la façon dont sa **phase** évolue d'une trame à l'autre, sont
plus simples en forme polaire : module `mag = sqrt(re² + im²)` et phase
`ph = atan2(im, re)`. `spectral.lib` convertit dans les deux sens :

```faust
sp = library("spectral.lib");
sp.polar           // un bin : (re, im) -> (mag, ph), ph dans (-π, π]
sp.cart            // un bin : (mag, ph) -> (re, im)
sp.topolar(N)      // les N/2 + 1 bins d'un demi-spectre, N + 2 signaux
sp.tocart(N)
sp.polarfx(N, f)   // le bin k passe par polar : f(k) : cart
```

`f(k)` reçoit l'indice du bin, puis la paire `(mag, ph)`, et rend la nouvelle
paire. Dans l'opérateur de trame, `x'` est la valeur de la **trame
précédente** et `~` boucle une fois par trame : un état par bin au fil du
temps s'écrit comme d'habitude en Faust.

Le cas le plus net en faveur de la forme polaire est le lissage d'un bin au
fil des trames. Lisser `(re, im)` moyenne des vecteurs qui tournent d'une
trame à l'autre, et un sinus stable s'annule ; lisser le module le laisse
intact. Mesuré sur un sinus à 1 kHz, N = 256 :

| | niveau RMS |
|---|---|
| entrée | 0,7071 |
| module lissé | 0,7070 |
| `(re, im)` lissés | 0,043, soit −24 dB |

### 6.2 Six effets en module et phase

Six programmes de `tests/corpus`, à N = 1024, de quelques lignes chacun
au-dessus de `sp.stft` (§7.1) :

| programme | par bin | ce qu'il fait |
|---|---|---|
| [`spectral_gate_1024`](../tests/corpus/spectral_gate_1024.dsp) | `mag * (mag > level), ph` | les partiels au-dessus d'un seuil passent, le bruit large bande disparaît |
| [`spectral_blur_1024`](../tests/corpus/spectral_blur_1024.dsp) | `smooth(mag), ph`, un pôle par trame | attaques étalées, partiels stables conservés |
| [`spectral_robot_1024`](../tests/corpus/spectral_robot_1024.dsp) | `mag, PI * k` | hauteur forcée à la cadence des trames SR / pas |
| [`spectral_whisper_1024`](../tests/corpus/spectral_whisper_1024.dsp) | `mag, PI * rnd(k)`, une nouvelle phase aléatoire par trame | enveloppe spectrale conservée, hauteur perdue |
| [`spectral_freeze_1024`](../tests/corpus/spectral_freeze_1024.dsp) | module et avance de phase maintenus, phase qui continue d'avancer | le son au moment du gel tient indéfiniment |
| [`spectral_cross_1024`](../tests/corpus/spectral_cross_1024.dsp) | module de l'entrée 1, phase de l'entrée 2 (`sp.stft2`) | les partiels de la porteuse sonnent là où le modulateur a de l'énergie |

Mesures à N = 256, 48 kHz, double précision :

- **gate** : sur un sinus d'amplitude 0,5 plus un bruit à 0,01, le sinus
  passe à son niveau (RMS 0,3535) et le bruit résiduel baisse de 17 dB ;
- **robot** : un sinus à 440 Hz ressort à 749 Hz, soit 48000 / 64 ;
- **chuchotement** : 24 % de l'énergie reste à ±50 Hz d'un sinus à 1 kHz
  (100 % en entrée). Le niveau baisse d'environ 6 dB : des trames qui se
  chevauchent avec des phases sans rapport s'additionnent en puissance, pas en
  amplitude ;
- **gel** : gelé, puis entrée coupée, un sinus à 1 kHz continue de sonner à
  999 Hz, RMS 0,685 ; sans gel, la sortie devient silencieuse ;
- **synthèse croisée** : un sinus à 880 Hz appliqué à une dent de scie à
  110 Hz laisse les partiels à 770, 880 et 990 Hz.

Le gel est l'effet qui a le plus besoin de la forme polaire. Il mesure de
combien la phase de chaque bin avance par pas puis, une fois gelé, maintient
le module et cette avance, et continue de faire tourner la phase :

```faust
frz = checkbox("freeze");
hold(c) = holdf ~ _ with { holdf(p, x) = select2(c, x, p); };

freeze(k, mag, ph) = (mag : hold(frz)), psi
with {
    adv = sp.bin_advance(N, k);                     // avance attendue par pas
    incr = adv + sp.princarg(ph - ph' - adv);       // avance mesurée
    step(p, x, inc) = select2(frz, x, sp.princarg(p + inc));
    psi = (ph, (incr : hold(frz))) : (step ~ _);
};

process = sp.stft(N, sp.polarfx(N, freeze));
```

Deux détails des exemples :

- Le robot utilise la phase `PI * k`, pas 0. Une phase nulle place
  l'impulsion de chaque trame sur son premier échantillon, là où la fenêtre de
  synthèse de `sp.stft` vaut 0, et l'essentiel du son est perdu ; `PI * k`
  place l'impulsion au milieu de la trame (+4 dB mesurés).
- En Faust, `,` lie plus fort que `:` : `mag : hold(frz), psi` se lit
  `mag : (hold(frz), psi)`. Écrire `(mag : hold(frz)), psi`.

## 7. Trames qui se chevauchent : la STFT

Avec `il.interleave`, les trames se suivent sans se chevaucher : le **pas**
(hop), la distance entre les débuts de deux trames, vaut N. Cela convient pour
une identité ou pour de l'analyse. Mais un effet qui modifie le spectre
modifie chaque trame indépendamment, et les frontières de trames deviennent
audibles sous forme de discontinuité, un clic, tous les N échantillons.

Le remède classique est la transformée de Fourier à court terme (STFT) : des
trames qui se chevauchent, pondérées chacune par une fenêtre, puis
additionnées. Tiré de
[`nffunction_stft_robot_ola_1024.dsp`](../tests/corpus/nffunction_stft_robot_ola_1024.dsp) :

```faust
hop = N / 2;
PI = 3.14159265358979323846;
wa(n) = 0.5 - 0.5 * cos(2.0 * PI * n / N);     // fenêtre de Hann périodique
win = par(n, N, *(wa(n)));

setmag(re, im) = sqrt(re * re + im * im), 0;
robot = par(k, N / 2 + 1, setmag);

process = il.interleave_hop(N, hop, win : rfft : robot : irfft);
```

- **Une trame tous les `hop` échantillons** au lieu de tous les N. Avec
  hop = N/2, chaque échantillon appartient à deux trames.
- **La fenêtre** fait apparaître puis disparaître chaque trame en fondu : elle
  vaut 0 aux bords et 1 au centre, de sorte que les bords d'une trame n'ont
  plus de poids.
- **Overlap-add** : `serializeout` additionne les trames qui couvrent le même
  tick.
- **COLA** (constant overlap-add) : deux fenêtres de Hann périodiques décalées
  de N/2 somment exactement à 1 en chaque échantillon. Avec un effet identité,
  le signal ressort inchangé, toujours avec N − 1 échantillons de retard, une
  fois les premières trames remplies.
  [`nffunction_stft_cola_1024.dsp`](../tests/corpus/nffunction_stft_cola_1024.dsp)
  le vérifie.

Le coût est d'une exécution de `FX` tous les `hop` échantillons : deux fois
plus d'exécutions qu'avec `interleave` pour hop = N/2. D'autres couples
fenêtre et pas conviennent, tant que les fenêtres décalées somment à une
constante.

### 7.1 Modifier la phase : `sp.stft`

La fenêtre ci-dessus n'est appliquée qu'avant la FFT. Tant que l'effet garde
la phase, chaque trame s'éteint encore en bord après la FFT inverse. Dès que
la phase change (robot, chuchotement, gel), ce n'est plus le cas, et les bords
de trame claquent. Le remède est une seconde fenêtre après la FFT inverse.

`sp.stft(N, FX)` fait les deux : une fenêtre de Hann périodique avant la FFT
et après l'inverse, et un pas de N/4. Les fenêtres au carré somment à 3/2 en
chaque échantillon, d'où un facteur 2/3 en sortie. Avec un effet identité, la
sortie est l'entrée retardée de N − 1.

```faust
sp = library("spectral.lib");
process = sp.stft(1024, sp.polarfx(1024, f));            // une entrée
process = sp.stft2(1024, FX);                            // deux entrées
```

`sp.stft2(N, FX)` découpe deux flux ensemble et donne à `FX` leurs bins côte à
côte, `(re_a, im_a, re_b, im_b)` pour chaque bin, pour la synthèse croisée, le
masquage d'un signal par un autre ou le mixage spectral. `FX` rend un seul
demi-spectre.

Coût. Un pas de N/4 exécute la paire de FFT quatre fois tous les N
échantillons. À N = 1024 en Faust pur, les exemples compilent en 9 à 23 s
(`faustprobe`, release) et le gel calcule 77 fois plus vite que le temps réel.
Mais la FFT de chaque trame s'exécute d'un coup : le pire bloc de 64
échantillons a pris 59 % de son budget temps réel.

`sp.stft` utilise `sp.rfft`. `sp.stft_with(N, RFFT, IRFFT, FX)` et
`sp.stft2_with` prennent la paire de FFT en paramètre, par exemple la FFT C de
`nffunction` (§8.1), sans changer l'effet :

```faust
process = sp.stft_with(1024, rfft, irfft, sp.polarfx(1024, f));   // rfft, irfft : nffunction
```

## 8. Choisir la FFT

### 8.1 Une disposition du spectre, deux FFT

Le harnais ne dépend pas de la FFT, pas plus qu'un effet spectral écrit pour
la disposition en demi-spectre du §5.3. Deux paires de fonctions produisent et
consomment cette disposition :

```faust
il = library("interleave.lib");
sp = library("spectral.lib");

// Faust pur, tous les backends : sp.rfft / sp.irfft, construites sur an.fft / an.ifft
process = il.interleave(N, sp.rfft(N) : effet : sp.irfft(N));

// C, via nffunction : l'adaptateur de nffft.h (§15)
rfft  = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]),  "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");
process = il.interleave(N, rfft : effet : irfft);

// et dans les enveloppes STFT
process = sp.stft(N, effet);                        // sp.rfft / sp.irfft
process = sp.stft_with(N, rfft, irfft, effet);      // la paire nffunction
```

Le même `effet` s'insère dans les deux sans modification, et les deux donnent
les mêmes échantillons à l'arrondi près. Le choix se fait selon la cible et la
taille :

| | `sp.rfft` / `sp.irfft` | `nffunction` + adaptateur C (`nffft.h`) |
|---|---|---|
| écrite en | Faust : les papillons de `an.fft` déroulés à la compilation | C : radix-2 portable, ou Apple vDSP |
| nécessite | `analyzers.lib` dans le chemin d'import | l'en-tête d'adaptation pour compiler la sortie C/C++ |
| backends | tous | C et C++ seulement |
| dérivation avant (`fad`) | oui | non, dès que l'entrée de la FFT dépend d'une graine |
| coût à N = 256 \* | 10,4 ns/échantillon | 4,7 ns/échantillon |
| coût à N = 1024 \* | 40,1 ns/échantillon | 4,0 ns/échantillon |
| adaptée à | petits N, tous les backends, dérivation | grands N, cibles C/C++ |

\* Aller-retour FFT dans `il.interleave` avec `an.fft`, qu'enveloppe
`sp.rfft`, faust-rs en mode scalaire, `clang -O3`, Apple M5, 2026-10-13, une
seule machine
([proposition `nffunction`](../porting/nffunction-multiple-outputs-proposal-2026-10-08-fr.md)
§10). Valeurs indicatives.

### 8.2 Pourquoi la disposition de `nffunction` sert de référence

`an.fft` et la FFT réelle en C ne présentent pas le spectre de la même façon :
`an.fft` donne les N bins (2N fils), la FFT réelle seulement les bins 0 … N/2
(N + 2 fils). Il faut que l'une des deux dispositions soit celle pour laquelle
on écrit les effets, et adapter l'autre FFT à celle-ci. `sp.rfft`/`sp.irfft`
adaptent `an.fft` à la disposition en demi-spectre de `nffunction`, et non
l'inverse, pour une raison principale et trois raisons secondaires.

**Seul le demi-spectre donne un résultat bien défini.** Les deux conversions
ne sont pas symétriques. Passer du demi-spectre au spectre complet est exact et
unique : on recopie les bins du haut en miroir et on les conjugue. Passer du
spectre complet au demi-spectre jette la moitié haute, ce qui n'est sans perte
que si l'effet a gardé la symétrie conjuguée. Avec le spectre complet comme
référence, un effet qui casse la symétrie donnerait deux résultats différents
selon la FFT. Mesuré avec un masque écrit sur le spectre complet sous la forme
`m <= 3`, sans le miroir `min(m, N − m)` (N = 16, bruit blanc, double
précision) : le chemin `an.fft` et le chemin demi-spectre diffèrent de
**0,61** au maximum. Avec le demi-spectre comme référence, cela ne peut pas
arriver : il n'y a pas de moitié haute à rendre incohérente.

**On ne perd rien.** `il.interleave` prend un flux réel et rend un flux réel.
Garder la partie réelle après l'inverse remplace chaque bin par sa partie
symétrique, (Y[k] + conj(Y[N−k])) / 2 : tout effet écrit sur le spectre
complet équivaut donc à un effet sur le demi-spectre. Pour le masque
ci-dessus, cela donne un gain de 1 au DC et de 0,5 sur les bins 1 à 3 ; écrit
ainsi sur le demi-spectre, il rejoint le chemin `an.fft` à **4e-16** près. Le
spectre complet n'ajoute que la possibilité d'écrire un effet incohérent, et
l'erreur est silencieuse : ici, les bins 1 à 3 sortent à −6 dB, sans aucun
message.

Les trois raisons secondaires :

- **Coût.** L'effet est calculé sur N/2 + 1 bins au lieu de N.
- **Lisibilité.** Le bin k est la fréquence k · SR / N. Dans le spectre
  complet, les bins au-dessus de N/2 sont des fréquences négatives : un gain
  demande `min(m, N − m)`, un changement de phase un conjugué, soit deux
  occasions de se tromper.
- **La convention standard.** `numpy.fft.rfft`, FFTW (`r2c`), KissFFT
  (`kiss_fftr`) et vDSP une fois déplié donnent tous N/2 + 1 bins. Un
  adaptateur C se branche directement, et un résultat se compare tel quel avec
  numpy.

Le spectre complet est la bonne disposition pour des signaux *complexes* (un
signal analytique, deux canaux réels rangés en x + i·y, des données I/Q), où
les N bins portent de l'information. C'est une autre transformée, et non une
autre présentation de la même ; `nffunction` peut la déclarer aussi (2N
entrées vers 2N sorties). Pour `il.interleave`, du réel vers le réel, le
demi-spectre suffit toujours.

### 8.3 Utiliser `an.fft` directement

Sans `sp.rfft`, l'entrée de la FFT est complexe : on associe à chaque
échantillon une partie imaginaire nulle, et on ne garde que les parties
réelles après l'inverse :

```faust
an = library("analyzers.lib");
fx(N) = par(i, N, (_, 0)) : an.fft(N) : effet : an.ifft(N) : par(i, N, (_, !));
```

L'effet voit alors les N bins et doit lui-même garder le spectre symétrique.
Un gain réel g(k) doit vérifier g(k) = g(N − k) : pour un passe-bas, écrire
`float(min(k, N - k) <= kc)`, comme dans
[`ondemand_fft_lowpass_016.dsp`](../tests/corpus/ondemand_fft_lowpass_016.dsp).
C'est la forme des exemples `ondemand_fft_*` ; `sp.rfft`/`sp.irfft` rendent la
symétrie automatique.

## 9. Pièges

- **N** doit être une constante de compilation, et une puissance de deux pour
  les deux FFT. L'adaptateur `nffft.h` fournit N = 256, 1024 et 4096.
- **Multiplier deux spectres est une convolution *circulaire*.** Sans
  recouvrement ni zéros de bourrage, la queue d'un filtre revient au début de
  la trame. Utiliser `interleave_hop` avec une fenêtre COLA. Pour une
  convolution linéaire exacte, garder les données dans la première moitié de
  la trame et des zéros dans la seconde (pas N/2, fenêtre égale à 1 sur les
  fils 0 … N/2 − 1 et à 0 au-dessus), avec un noyau d'au plus N/2 + 1
  coefficients.
- **Les parties imaginaires du DC et de Nyquist sont ignorées** par la FFT
  réelle inverse. Y écrire une valeur n'a aucun effet.
- **La latence** est de N − 1 échantillons quel que soit le pas. Pour un
  mélange dry/wet, retarder la voie dry de `@(N-1)`.
- **Les programmes avec `nffunction`** produisent du source C ou C++, qu'il
  faut ensuite compiler avec l'en-tête d'adaptation dans le chemin d'inclusion :
  `-I tests/corpus/nffunction` pour la version portable, plus
  `-DNFFFT_USE_VDSP -framework Accelerate` pour vDSP sous macOS.

## 10. Exemples

| programme | ce qu'il montre |
|---|---|
| [`nffunction_fft_roundtrip_id_1024.dsp`](../tests/corpus/nffunction_fft_roundtrip_id_1024.dsp) | aller-retour `rfft : irfft` : wet = dry retardé de N − 1 |
| [`nffunction_fft_lowpass_1024.dsp`](../tests/corpus/nffunction_fft_lowpass_1024.dsp) | passe-bas brutal, coupure réglable par un slider |
| [`nffunction_stft_cola_1024.dsp`](../tests/corpus/nffunction_stft_cola_1024.dsp) | fenêtre de Hann, pas N/2 : les fenêtres somment à 1 |
| [`nffunction_stft_robot_ola_1024.dsp`](../tests/corpus/nffunction_stft_robot_ola_1024.dsp) | voix de robot sur une STFT |
| `ondemand_fft_*_016.dsp`, `ondemand_stft_*_016.dsp` | les mêmes programmes avec `an.fft` utilisée directement (§8.3), à N = 16 |
| `spectral_*_1024.dsp` | six effets en module et phase sur `sp.stft` (§6.2) |
| [`nffunction_stft_freqshift_1024.dsp`](../tests/corpus/nffunction_stft_freqshift_1024.dsp) | un décalage de fréquence par vocodeur de phase sur `sp.stft_with` avec la FFT C |

Pour faire tourner un programme `nffunction_*` sur tous les backends,
remplacer son `rfft` et son `irfft` par `sp.rfft(N)` et `sp.irfft(N)` :
l'effet ne change pas.

---

# Partie II — Référence technique

## 11. Définitions exactes

Tirées de [`libraries/interleave.lib`](../libraries/interleave.lib) :

```faust
frame_clock(N)          = ((+(1) : %(N)) ~ _) == 0;
frame_clock_hop(N, HOP) = ((+(1) : %(HOP)) ~ _) == 0;
serialize_in(N)         = _ <: par(i, N, @(N-1-i));
serialize_out(N, clk)   = (clk, par(j, N, _)) : serializeout(N);

interleave(N, FX) = serialize_in(N) : od : serialize_out(N, frame_clock(N))
with { od = (frame_clock(N), par(i, N, _)) : ondemand(FX); };

interleave_hop(N, HOP, FX) =
    serialize_in(N) : od : serialize_out(N, frame_clock_hop(N, HOP))
with { od = (frame_clock_hop(N, HOP), par(i, N, _)) : ondemand(FX); };
```

Tous les signaux valent 0 pour t < 0.

- **Horloges.** Le compteur de `frame_clock_hop(N, h)` part de l'état 0 et
  vaut donc 1 à t = 0. L'horloge se déclenche (vaut 1) quand
  t ≡ h − 1 (mod h), aux instants t = h − 1, 2h − 1, … `frame_clock(N)` est
  `frame_clock_hop(N, N)`.
- **`serialize_in(N)`** a N sorties :
  $y_i(t) = x(t - (N-1-i))$ pour $0 ≤ i < N$. La voie 0 est l'échantillon le
  plus ancien, la voie N − 1 l'échantillon courant.
- **`ondemand(FX)`**, d'horloge H, ne fait avancer `FX` qu'aux ticks où
  H ≠ 0 et maintient ses sorties entre-temps
  ([`ondemand-note-fr.md`](ondemand-note-fr.md)).
- **`serializeout(N)`**, de signal de déclenchement H et de voies
  $y_0 … y_{N-1}$, a une sortie :
  $$\mathrm{out}(t) = \sum_{j=0}^{N-1} [H(t-j) ≠ 0]\; y_j(t-j).$$
  Avec F l'ensemble des ticks de déclenchement, la substitution τ = t − j
  donne la forme overlap-add :
  $$\mathrm{out}(t) = \sum_{τ ∈ F,\; t-N < τ ≤ t} y_{t-τ}(τ).$$
  La trame d'un déclenchement en τ est déposée sur les ticks τ … τ + N − 1, la
  voie 0 au tick du déclenchement lui-même, et les trames qui se chevauchent
  s'additionnent.

**Latence.** Avec un `FX` identité, un déclenchement en τ porte
$y_j(τ) = x(τ-(N-1-j))$ et l'émet en τ + j. L'échantillon x(s), avec
s = τ − N + 1 + j, ressort donc en s + N − 1. Avec un pas N, chaque
échantillon est couvert par exactement une trame ; avec un pas plus petit, par
⌈N/hop⌉ trames, et la fenêtre doit faire sommer leurs contributions à 1. Les
ancres normatives sont `interleave(N, id) = @(N−1)` et
`interleave(2, id) = mem`
([`ondemand_pipeline.rs`](../crates/compiler/tests/ondemand_pipeline.rs)).

## 12. `serialize_in` : une ligne à retard lue en N points

`serialize_in(N)` est une seule ligne à retard de N − 1 échantillons, lue en N
points. Quand ces lectures alimentent un bloc `ondemand`, faust-rs les fait à
l'intérieur de la garde du bloc : la ligne est écrite une fois par
échantillon, et les N lectures ont lieu une fois par déclenchement. Mesuré à
2,9 ns/échantillon pour N = 256 et 3,2 ns/échantillon pour N = 1024. Elle
reste donc du code de bibliothèque. Le nom `serializein` est réservé à une
primitive, au cas où apparaîtrait une collecte que la bibliothèque ne sait pas
compiler efficacement.

## 13. `ondemand` : le bloc par trame

Le corps de `ondemand(FX)` est émis dans une région gardée de la boucle
d'échantillons, `if (clock != 0) { … }`. Ses sorties sont stockées dans des
variables par instance et lues à chaque tick par le consommateur : ce sont les
valeurs maintenues.

Un appel `nffunction` dont les arguments varient au rythme des trames est
placé dans cette région gardée. Le code généré écrit la fenêtre directement
dans le tableau d'arguments de l'appel et lit les résultats dans son tableau
de résultats. La seule copie restante est le maintien des résultats par
`ondemand` (`fPerm*`).

## 14. `serializeout` : l'anneau d'overlap-add

### 14.1 Pourquoi une primitive

Jusqu'au 2026-10-13, `serialize_out` était du code de bibliothèque :

```faust
up0(H, y)           = y * (H != 0);
serialize_out(N, H) = par(j, N, up0(H) : @(j)) :> _;
```

Cela fait N lignes à retard de longueurs 0 … N − 1, soit N(N − 1)/2 = 523 776
échantillons à N = 1024, toutes avancées à chaque échantillon.
`interleave(1024, identité)` coûtait ≈ 3130 ns/échantillon, dont 99 % dans
`serialize_out` ; une FFT et une IFFT complètes dans le bloc n'ajoutaient rien
de mesurable. Reconnaître l'idiome dans le compilateur a été écarté : la
normalisation remodèle les sommes, et la reconnaissance casserait sans bruit.
D'où la primitive `serializeout(N)` : une boîte à N + 1 entrées, le signal de
déclenchement en premier (la convention de `ondemand`), et une sortie.

### 14.2 État et algorithme par tick

Par instance :

- un **anneau** A[L] du type de la sortie, L étant la plus petite puissance de
  deux ≥ N ;
- un **curseur** p, un `int` dans [0, L), la case de l'anneau du tick courant.

Les deux sont remis à zéro par `instanceClear`. À chaque tick :

```
entrée : valeur de déclenchement h, voies y[0 .. N-1]
si h ≠ 0 :                                 # dépôt : une fois par déclenchement
    pour j de 0 à N-1 :
        A[(p + j) & (L-1)] += y[j]
out  = A[p]                                # lecture : une fois par tick
A[p] = 0                                   # effacement
p    = (p + 1) & (L-1)                     # avance
```

L'anneau est un agenda des N ticks à venir. Un déclenchement inscrit sa trame
dans les N cases suivantes, en l'ajoutant à ce que les trames précédentes y
ont déjà écrit. Chaque tick lit la case du jour, la vide pour sa prochaine
utilisation L ticks plus tard, et avance.

### 14.3 Déroulé : N = 4, pas 2

Les trames `a`, `b`, `c` se déclenchent à t = 0, 2, 4. `^` marque la case du
tick courant.

| t | déclenchement | anneau après le dépôt | sortie | anneau après l'effacement |
|---|---|---|---|---|
| 0 | `a` | `[a0^, a1, a2, a3]` | a0 | `[0, a1, a2, a3]` |
| 1 | — | `[0, a1^, a2, a3]` | a1 | `[0, 0, a2, a3]` |
| 2 | `b` | `[b2, b3, a2+b0^, a3+b1]` | a2+b0 | `[b2, b3, 0, a3+b1]` |
| 3 | — | `[b2, b3, 0, a3+b1^]` | a3+b1 | `[b2, b3, 0, 0]` |
| 4 | `c` | `[b2+c0^, b3+c1, c2, c3]` | b2+c0 | … |

À t = 2, la trame `b` fait le tour de l'anneau : b2 et b3 arrivent dans les
cases 0 et 1, lues et effacées à t = 0 et 1. Sans l'effacement, t = 4
sortirait a0 + b2 + c0.

### 14.4 Correction

Invariant, juste après le dépôt du tick t : pour 0 ≤ k < N, la case
(t + k) mod L contient la somme des contributions à out(t + k) des
déclenchements déjà vus, et toutes les autres cases contiennent 0.

- La lecture en t rend une somme complète, car un déclenchement en τ > t
  n'écrit que des positions ≥ τ.
- Les N positions écrites par un déclenchement sont des cases distinctes, car
  L ≥ N.
- La seule position qu'un déclenchement en t + 1 ajoute au-delà de la fenêtre
  précédente est t + N. Toutes les positions jusqu'à t ont été effacées : sa
  case contient 0 avant l'écriture, et aucune somme périmée ne subsiste.

La preuve complète est dans la
[spécification](../porting/serializein-serializeout-spec-2026-10-13-en.md).

### 14.5 Ordre au sein d'un tick

Le dépôt d'un déclenchement en τ se fait **avant** la lecture de τ, puisque la
voie 0 appartient à la sortie du tick de déclenchement. Les voies sont lues
**après** l'exécution, en τ, du bloc `ondemand` qui les produit. Se tromper
sur l'un ou l'autre ordre décale ou perd une trame.

### 14.6 Typage et différences numériques

- La nature de la sortie est la jonction des natures des voies. Les voies
  entières sont additionnées avec la même addition modulaire que la
  bibliothèque.
- L'intervalle de sortie est celui de la somme de bibliothèque,
  $\sum_j \mathrm{hull}(I_j ∪ \{0\})$ : le dimensionnement des retards en aval
  ne change pas.

La primitive est exacte dans les réels. Avec des voies flottantes, elle
diffère de la somme de bibliothèque de trois façons voulues :

- **Ordre de sommation.** Les trames qui se chevauchent sont additionnées dans
  l'ordre des déclenchements. Avec au plus deux contributions par sortie
  (pas ≥ N/2, le cas COLA habituel), les résultats sont identiques. Avec trois
  ou plus, les derniers bits peuvent différer, dans la borne d'arrondi d'une
  somme de K termes.
- **Voies non finies.** La bibliothèque multipliait par 0 une voie maintenue
  infinie aux ticks sans déclenchement, ce qui produisait des NaN. La
  primitive ne lit les voies qu'aux déclenchements.
- **Zéro signé.** Un −0 de la somme de bibliothèque peut sortir +0.

### 14.7 Coût

O(N) additions par déclenchement et O(1) travail par tick : O(N/hop) par tick
en moyenne, O(1) quand le pas est proportionnel à N.
`interleave(1024, identité)` est passé de ≈ 3130 à 6,2 ns/échantillon.

## 15. L'adaptateur de FFT réelle

### 15.1 Déclarer l'appel : `nffunction`

```faust
rfft = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]), "nffft.h", "");
//                 └─ sorties ─┘  └─ -single ─┘ └─ -double ─┘ └entrées┘ en-tête   bibliothèque
```

- La liste avant les noms décrit les sorties, la liste après eux les entrées.
  `float[K]` signifie K ports scalaires consécutifs de type `float`, et non un
  signal à valeur tableau. K est une expression constante, au moins 1.
- La variante de nom suit la précision : la première pour `-single`, la
  seconde pour `-double`. La quadruple précision et la virgule fixe sont
  refusées.
- L'ABI C est `void nom(const T* in, U* out)`. La version 1 n'accepte que des
  listes homogènes (tout `int` ou tout `float` de chaque côté).
- L'appel a lieu une fois par `(descripteur, arguments, contexte d'horloge)`,
  et ses M sorties lisent le tableau de résultats.

Le compilateur ne déduit rien du nom. La convention de signe, la
normalisation et la disposition du spectre relèvent de l'adaptateur.

### 15.2 Le contrat de `nffft.h`

[`nffft.h`](../tests/corpus/nffunction/nffft.h) définit, pour
N ∈ {256, 1024, 4096} et les deux précisions (`f`, `d`) :

- **`nf_rfft<N>`** : N entrées réelles vers N + 2 sorties,
  $$X[k] = \sum_{n=0}^{N-1} x[n]\, e^{-2i\pi kn/N}, \qquad
  \texttt{out}[2k] = \mathrm{Re}\,X[k],\;
  \texttt{out}[2k+1] = \mathrm{Im}\,X[k], \qquad 0 ≤ k ≤ N/2.$$
  Sans mise à l'échelle. `out[1]` et `out[N+1]` valent 0 pour une entrée
  réelle.
- **`nf_irfft<N>`** : N + 2 entrées dans la même disposition vers N sorties
  réelles. Elle reconstruit la moitié haute par $X[N-k] = \overline{X[k]}$
  pour 1 ≤ k < N/2, puis calcule
  $$x[n] = \frac{1}{N}\,\mathrm{Re}\sum_{k=0}^{N-1} X[k]\, e^{+2i\pi kn/N}.$$
  Une partie imaginaire sur le DC ou sur Nyquist ne contribue qu'à la partie
  imaginaire du résultat, qui est jetée : `in[1]` et `in[N+1]` sont donc
  ignorés. `nf_irfft(nf_rfft(x)) = x` à l'arrondi près.

Deux implémentations :

- **Portable** (par défaut) : une FFT complexe radix-2 itérative, calculée en
  double précision pour les deux variantes.
- **vDSP** (`-DNFFFT_USE_VDSP`, simple précision, macOS, édition de liens avec
  `-framework Accelerate`). Le format réel natif de vDSP est compacté : DC dans
  la partie réelle de la case 0, Nyquist dans sa partie imaginaire, résultat
  direct multiplié par 2. L'adaptateur le déplie vers la disposition ci-dessus
  et multiplie par 0,5 ; l'inverse le recompacte et multiplie par 1/N. Les
  plans vDSP sont créés au premier appel et partagés par toutes les
  instances : dans la version 1, la durée de vie d'un plan FFT relève de
  l'adaptateur.

Pour utiliser une autre bibliothèque FFT (FFTW, KissFFT, …), écrire un
adaptateur qui respecte le même contrat, ou adapter le code Faust à sa
disposition.

### 15.3 Conventions de `an.fft`, pour comparaison

- `an.fft(N)` : N entrées complexes en paires `(re, im)` entrelacées vers N
  bins complexes entrelacés de la même façon, sans mise à l'échelle.
  `an.ifft(N)` applique le facteur 1/N, si bien que `an.fft(N) : an.ifft(N)`
  est l'identité.
- `serialize_in(N) : par(i, N, (_, 0))` est `an.rtocv_chrono(N)` : ordre
  chronologique, donc DFT standard. `an.rtocv` place l'échantillon le plus
  récent en premier et donne la DFT de la fenêtre retournée dans le temps ; ne
  pas le mélanger avec `serialize_in`.

### 15.4 `sp.rfft` et `sp.irfft`

La paire en Faust pur de [`spectral.lib`](../libraries/spectral.lib) donne
à `an.fft` le contrat de `nffft.h` (§15.2) :

```faust
an = library("analyzers.lib");

rfft(N) = par(i, N, (_, 0)) : an.fft(N) : an.c_select_pos_freqs(N);

irfft(N) = full : an.ifft(N) : par(i, N, (_, !))
with {
    k(m) = min(m, N - m);
    full = route(N + 2, 2 * N, par(m, N, (2 * k(m) + 1, 2 * m + 1, 2 * k(m) + 2, 2 * m + 2)))
         : par(m, N, (_, *(1 - 2 * (m > N / 2))));
};
```

- `rfft` rend la trame complexe, calcule la FFT complète et garde les bins
  0 … N/2.
- `irfft` reconstruit le spectre complet : le bin m complet lit le bin
  min(m, N − m) du demi-spectre, avec sa partie imaginaire changée de signe
  au-dessus de N/2. Le `route` n'est que du câblage ; il reste à l'exécution
  N/2 − 1 négations par trame. Les parties imaginaires du DC et de Nyquist
  atteignent `an.ifft` mais ne contribuent qu'à la partie imaginaire du
  résultat, qui est jetée : elles sont donc ignorées, comme par `nf_irfft`.
- `analyzers.lib` est importée une seule fois, en tête de `spectral.lib`
  (`an = library("analyzers.lib");`). Une bibliothèque liée ainsi n'est lue
  que si une définition qui l'utilise l'est : un programme qui n'utilise que
  les conversions de `spectral.lib`, ou que `interleave.lib`, ne la lit
  jamais.

[`spectral_lib.rs`](../crates/compiler/tests/spectral_lib.rs) vérifie la
disposition contre une DFT directe, la reconstruction d'un demi-spectre
quelconque (avec des parties imaginaires non nulles sur le DC et Nyquist),
l'aller-retour, une rotation de phase qui doit donner un retard circulaire (un
gain ne révèle pas l'oubli d'un conjugué, une rotation si),
`interleave(N, rfft : irfft) = @(N−1)`, et que seules les deux fonctions FFT
lisent `analyzers.lib`. Les tests tournent avec une `analyzers.lib` locale au test
(une DFT directe avec les conventions du §15.3) : ils n'ont besoin d'aucun
Faust installé. Avec la vraie `analyzers.lib`, les mêmes programmes
concordent avec des références écrites à la main sur le spectre complet à
1e-15 près.

### 15.5 Le reste de `spectral.lib`

| fonction | entrées → sorties | contrat |
|---|---|---|
| `polar` | 2 → 2 | `(re, im)` → `(sqrt(re² + im²), atan2(im, re))`, phase dans (−π, π], 0 pour un bin nul |
| `cart` | 2 → 2 | `(mag, ph)` → `(mag·cos ph, mag·sin ph)`, toute phase réelle |
| `topolar(N)`, `tocart(N)` | N+2 → N+2 | `polar`, `cart` sur chacun des N/2 + 1 bins |
| `polarfx(N, f)` | N+2 → N+2 | le bin k passe par `polar : f(k) : cart` |
| `princarg` | 1 → 1 | `p − 2π·floor(p/2π + 1/2)`, dans [−π, π) |
| `stft_hop(N)` | constante | N/4 |
| `bin_advance(N, k)` | constante | 2π·k·stft_hop(N)/N, l'avance par pas d'une sinusoïde centrée sur le bin k |
| `hann(N)` | N → N | Hann périodique, `0,5 − 0,5·cos(2πn/N)` sur la voie n |
| `stft(N, FX)` | 1 → 1 | `il.interleave_hop(N, N/4, hann : rfft : FX : irfft : hann : ×2/3)` |
| `stft2(N, FX)` | 2 → 1 | les deux flux découpés par la même horloge ; `FX` reçoit `2N+4` voies, le bin k de a en 4k, 4k+1, celui de b en 4k+2, 4k+3, et rend N+2 |
| `stft_with(N, RFFT, IRFFT, FX)`, `stft2_with(...)` | 1 → 1, 2 → 1 | `stft`, `stft2` sur une autre paire de FFT au contrat de `rfft`/`irfft` ; `stft(N, FX) = stft_with(N, rfft(N), irfft(N), FX)` |

`spectral_lib.rs` vérifie aussi `topolar` contre `hypot`/`atan2` et son
aller-retour par `tocart`, `princarg` sur des valeurs au-delà de ±π, `stft`
avec un effet identité en forme polaire égal à `@(N−1)`, l'appariement des
bins de `stft2` (garder les bins de l'une des entrées rend cette entrée), et
chaque exemple à N = 32 :

- le gate laisse passer, échantillon par échantillon, un sinus au-dessus du
  seuil et supprime un sinus en dessous ;
- le flou garde un sinus dont la phase tourne de 3π/2 par pas, là où le même
  lissage sur `(re, im)` le ramène sous 20 % ;
- le robot se répète à chaque pas ;
- le chuchotement garde de l'énergie et n'est plus corrélé à l'entrée ;
- le gel fait tenir un sinus, à son niveau et à sa fréquence, après l'arrêt de
  l'entrée, et devient silencieux sans gel ;
- la synthèse croisée met plus de 90 % de la puissance autour du bin du
  modulateur.

Mutations détectées : les bins des deux entrées de `stft2` échangés (2 tests
échouent), le gel sans maintien de l'avance de phase (il devient silencieux).

## 16. Matrice de support

| | `serialize_in` | `serializeout` | `nffunction` |
|---|---|---|---|
| backends | tous | tous : compilée en FIR ordinaire (une table, des lectures, des écritures, un bloc gardé) ; les tests tournent sur l'interpréteur | C et C++ seulement (`FRS-EXEC-NFFUNCTION-BACKEND`, `FRS-CGEN-RUST-0003`) |
| mode vectoriel | oui | repli scalaire (`FRS-VEC-FALLBACK-SERIALIZEOUT`) | repli scalaire (`FRS-VEC-FALLBACK-NFFUNCTION`) |
| `fad` | oui | oui : le nœud appliqué aux tangentes des voies | tangente nulle exacte si aucun argument ne dépend d'une graine, refusé sinon (`FRS-PROP-0001`) |
| `rad` | oui | refusé (`FRS-PROP-0001`) : son adjoint lit l'adjoint de sortie en avance | refusé (`FRS-PROP-0001`) |
| Faust C++ | nécessite `ondemand` (inconnu) | mot-clé inconnu | mot-clé inconnu |

En mode vectoriel, un repli compile le programme par le chemin scalaire et en
indique la raison. `spectral.lib` est du Faust ordinaire (`an.fft`, `route`,
arithmétique, `atan2`) : elle n'a pas d'autre restriction que celles de
`serializeout`.

## 17. Coûts

| étape | fréquence | travail |
|---|---|---|
| `serialize_in` | chaque échantillon | O(1) écriture, N lectures par déclenchement |
| fenêtre + FFT + effet + IFFT | une fois par pas | O(N log N) |
| dépôt de `serializeout` | une fois par pas | N additions |
| lecture de `serializeout` | chaque échantillon | O(1) |

En moyenne, environ (N log N)/hop opérations par échantillon.

| mesure (faust-rs scalaire, `clang -O3`, Apple M5, 2026-10-13) | N = 256 | N = 1024 |
|---|---:|---:|
| `serialize_in` vers `ondemand` | 2,9 | 3,2 |
| `interleave(N, identité)`, `serialize_out` de bibliothèque | — | ≈ 3130 |
| `interleave(N, identité)`, `serializeout` | — | 6,2 |
| FFT + IFFT dans `interleave`, `an.fft` | 10,4 | 40,1 |
| FFT + IFFT dans `interleave`, `nffunction` (vDSP) | 4,7 | 4,0 |

Valeurs en ns/échantillon, une seule machine, indicatives.

## 18. Références

- [`libraries/interleave.lib`](../libraries/interleave.lib) : le harnais.
- [`libraries/spectral.lib`](../libraries/spectral.lib) : la paire de FFT, les
  conversions et les enveloppes STFT.
- [`serializein-serializeout-spec-2026-10-13-en.md`](../porting/serializein-serializeout-spec-2026-10-13-en.md) :
  spécification de `serializeout`, preuve, décisions, mesures.
- [`interleave-spectral-primitive-2026-07-07-en.md`](../porting/interleave-spectral-primitive-2026-07-07-en.md) :
  la convention de phase de `interleave`.
- [`nffunction-multiple-outputs-proposal-2026-10-08-fr.md`](../porting/nffunction-multiple-outputs-proposal-2026-10-08-fr.md) :
  `nffunction`, syntaxe, ABI, version 1.
- [`ondemand-note-fr.md`](ondemand-note-fr.md) : les domaines d'horloge.
- [`ondemand-fft-spectral-comparison-en.md`](ondemand-fft-spectral-comparison-en.md) :
  la FFT en Faust pur comparée à d'autres environnements spectraux.
- Tests : [`serializeout.rs`](../crates/compiler/tests/serializeout.rs),
  [`ondemand_pipeline.rs`](../crates/compiler/tests/ondemand_pipeline.rs),
  [`nffunction.rs`](../crates/compiler/tests/nffunction.rs),
  [`spectral_lib.rs`](../crates/compiler/tests/spectral_lib.rs).
