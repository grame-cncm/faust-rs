# Apprendre des paramètres DSP dans Faust : tutoriel pour débutant

Version anglaise :
[optimizers-ddsp-tutorial-en.md](optimizers-ddsp-tutorial-en.md) (même
contenu ; garder les deux versions synchronisées). Contexte et justification
des choix : [optimizers-overview-fr.md](optimizers-overview-fr.md).

Ce tutoriel suppose que vous savez lire et écrire du Faust ordinaire, et rien
d'autre. Il part d'un gradient écrit à la main et finit sur des programmes qui
apprennent dans le graphe Faust : un gain, le pôle d'un filtre, la fréquence
et le Q d'un filtre résonant, les cinq coefficients d'un biquad maintenus
stables par des coefficients de réflexion, seize coefficients de FIR obtenus
d'un seul balayage inverse, un annuleur d'écho et un petit réseau de neurones.

En chemin, la perte devient la vôtre à écrire, la mise à jour reçoit un
schedule, un gating, une lecture et une remise à zéro, Newton résout ce qui n'a
pas à être appris, `rad` remet ses gradients à un hôte au lieu d'avancer dans le
graphe, et `ondemand` fait tourner un optimiseur à sa propre cadence — une
perte spectrale une fois par trame pendant que le gradient reste à cadence
audio. Un chapitre est pour les cas où le départ est faux : lire le paysage
avant de choisir un optimiseur, partir d'une estimation, lancer plusieurs
départs, redémarrer quand rien ne progresse, élargir le bassin par la perte,
et descendre sans aucun gradient. Le dernier prend un programme existant,
mesure l'effet de ses curseurs et les apprend sans le réécrire. À la fin,
vous saurez vers quel outil
vous tourner quand quelque chose ne converge pas. Chaque programme a été
exécuté sur le compilateur courant ; les valeurs que vous devez observer sont
données après chacun.

## 0. Mise en place

Compiler avec le répertoire des bibliothèques locales au projet et celui des
bibliothèques standard de Faust sur le chemin d'import, et en double précision — les gradients des filtres récursifs perdent
vite en précision en simple précision :

```sh
faust-rs -double -I libraries -I <faustlibraries> -lang cpp programme.dsp
```

Pour *voir* un programme apprendre sans brancher d'audio, `faustprobe` le rend
hors ligne et imprime des trames choisies et des statistiques. Tous les
exemples ci-dessous ont été vérifiés avec lui, et
`crates/cranelift-ffi/tests/tutorial_examples.rs` les garde vérifiés : il
extrait chaque programme de cette page, l'exécute comme le texte l'indique
et contrôle les chiffres cités à sa suite. La partie de la commande qui ne
change jamais est celle du compilateur : la double précision et le chemin
d'import (remplacer `<faustlibraries>` par le répertoire qui contient
`stdfaust.lib`) :

```sh
FP="faustprobe --double -I libraries -I <faustlibraries>"
```

Chaque exemple donne ensuite les options de sa propre exécution, à placer
entre `$FP` et le programme : `-n` est le nombre de trames rendues,
`--every N` imprime une trame sur N, `--skip` fait commencer plus tard les
trames imprimées et les statistiques, `--quiet` n'imprime que les
statistiques par sortie (crête, rms, dc), et `--in sine:220` injecte une
sinusoïde là où le programme a une entrée (la plupart des programmes de
cette page n'en ont pas et ne prennent pas de `--in`). Le premier exemple
se lit :

```sh
$FP -n 1200 --every 200 programme.dsp
```

Le reste est dans
[docs/faustprobe-user-guide-en.md](../docs/faustprobe-user-guide-en.md).

La bibliothèque se charge avec un préfixe :

```faust
op = library("optimizers.lib");
```

### 0.1 Les valeurs dépendent des bibliothèques

Les programmes de cette page passent par les bibliothèques standard de Faust,
et `fad` et `rad` dérivent ce code exactement tel qu'il est écrit, pas le
filtre ou l'oscillateur idéal qu'il représente. Une descente cumule ensuite ce
que voient les dérivées, pas après pas. Les valeurs citées ici appartiennent
donc à un état des bibliothèques, et un changement qu'on entendrait à peine
peut les déplacer :

- **Le même filtre, réalisé autrement.** Deux réalisations d'une même
  fonction de transfert, par exemple une forme directe et un intégrateur
  trapézoïdal, donnent la même sortie tant que les paramètres restent
  constants. L'apprentissage déplace les paramètres à chaque mise à jour, et
  les deux réalisations ne répondent pas de la même façon à un coefficient
  qui bouge. Le chemin de la descente change un peu ; son point d'arrivée, en
  général, non.
- **Un signal de test corrigé.** Un oscillateur qui perd une petite
  composante continue ou gagne un meilleur échantillon de transition change
  l'entrée du programme, et la perte et les gradients changent avec elle.
- **Une borne de sécurité.** Une bibliothèque borne un paramètre là où une
  formule casserait, par exemple une fréquence limitée juste sous Nyquist ou
  un gain plancher. Au-delà de la borne, la dérivée vaut exactement zéro. Une
  borne qui n'agit jamais sur un son joué à la main peut donc arrêter une
  descente qui y pousse un paramètre, avec un gradient nul et sans erreur.

Ce qu'il faut en retenir :

- Lire d'abord la forme d'une exécution : où elle converge, à quelle vitesse,
  l'ordre de grandeur du résidu. Lire ses derniers chiffres ensuite. Les
  valeurs du milieu d'une descente sont les premières à bouger.
- Avec une valeur à soi, noter le commit des bibliothèques et celui du
  compilateur (`faust-rs --version` le donne).
- Quand une exécution change après une mise à jour des bibliothèques, chercher
  quelle fonction du modèle a changé : `git log` sur les bibliothèques, ou une
  bissection sur leurs commits avec le programme comme test. Le changement est
  souvent une amélioration voulue, que l'apprentissage se trouve mesurer.
- Si un gradient vaut exactement 0 là où on en attendait un, chercher un
  `min`, un `max` ou un `select2` dans la définition de la fonction que
  traverse le paramètre.

## 1. La plus petite boucle d'apprentissage, à la main

Commençons par un gain. Un système caché multiplie un signal par `0,7` ; nous
entendons sa sortie (la **cible**) et l'entrée, et nous voulons que notre propre
gain `g` s'y accorde.

Quatre idées, dans l'ordre où elles apparaissent dans le code :

- **modèle** : ce que nous calculons, `g * x` ;
- **perte** : à quel point nous nous trompons à cet échantillon,
  `(g * x - cible)^2` — au carré pour qu'elle soit positive et lisse ;
- **gradient** : comment la perte varie quand `g` varie. Pour cette perte,
  c'est `2 (g x - cible) x` : positif quand `g` est trop grand, négatif quand
  il est trop petit ;
- **mise à jour** : déplacer `g` à l'opposé du gradient,
  `g <- g - lr * gradient`, où la vitesse d'apprentissage `lr` fixe la taille
  du pas.

Ces quatre idées ensemble sont la **descente de gradient** : la perte est
une cuvette au-dessus de `g`, le gradient est la pente de la cuvette au `g`
courant, et chaque pas glisse un peu le long de la pente ; là où la pente
est nulle, au fond, `g * x = cible`, les pas s'arrêtent. Rien n'est résolu
en forme close — la réponse `0,7` n'est jamais calculée, seulement
approchée, un pas par échantillon, la vitesse d'apprentissage décidant de
la longueur de chaque pas : trop petite et l'on rampe, trop grande et l'on
dépasse le fond et l'on diverge. La version présentée ici, où chaque pas
utilise le gradient du seul échantillon courant plutôt que celui de tout un
enregistrement, est la descente de gradient *stochastique*, que le
traitement du signal connaît depuis 1960 sous le nom d'algorithme LMS ; la
bibliothèque l'emballe dans `op.sgd_g` et propose d'autres pas sur le même
gradient (section 3, section 5.3).

La mise à jour a besoin de mémoire : le nouveau `g` dépend du précédent. En
Faust, la mémoire est la récursion, et `~ _` renvoie la sortie précédente comme
entrée de l'échantillon suivant. Voici la boucle écrite à la main et, à côté,
la même boucle où `fad` calcule la dérivée à notre place :

```faust
import("stdfaust.lib");
x = no.noise;
target = 0.7 * x;
lr = 0.01;
loss(g) = (g * x - target) * (g * x - target);
// gradient écrit à la main : d/dg (g x - t)^2 = 2 (g x - t) x
g_manual = (\(g).(g - lr * 2.0 * (g * x - target) * x)) ~ _;
// le même gradient calculé par fad
g_fad = (\(g).(g - lr * (fad(loss(g), g) : !, _))) ~ _;
process = g_manual, g_fad, g_manual - g_fad;
```

`fad(loss(g), g)` renvoie deux signaux, la perte et sa dérivée par rapport à
`g` ; `: !, _` jette le premier et garde le second. La graine `g` est
l'argument de la lambda, c'est-à-dire la valeur précédente de la récursion.

Exécutez (`-n 1200 --every 200`). Les deux gains montent de 0 à `0,699` en
environ 1 000 échantillons (23 ms), et la troisième sortie — la différence
entre la dérivée manuelle et la dérivée automatique — vaut exactement `0` à
chaque trame. C'est toute la promesse de la différenciation automatique : la
dérivée de votre programme, exacte, sans l'écrire.

> **Pourquoi ça converge.** Le gradient pointe vers le haut de la perte ; faire
> un pas à l'opposé descend. Avec `lr = 0,01` et un bruit de variance unité, la
> constante de temps effective est d'environ `1 / (lr * E[x^2])` ≈ 300
> échantillons.

## 2. Lire `fad` et `rad`

Avant d'utiliser la bibliothèque, regardez ce que renvoient les primitives.
Deux sliders, un produit :

```faust
x = hslider("x", 2.0, 0.0, 10.0, 0.01);
y = hslider("y", 3.0, 0.0, 10.0, 0.01);
process = fad(x * y, (x, y)), rad(x * y, (x, y));
```

Exécutez avec `-n 1` : les six sorties sont `6, 3, 2, 6, 3, 2`.

- `fad(expr, (s0, s1))` donne chaque sortie d'`expr` suivie de ses dérivées
  par rapport à chaque graine : `[x*y, d/dx = y, d/dy = x]`.
- `rad(expr, (s0, s1))` donne toutes les sorties d'`expr`, puis les
  gradients : les mêmes nombres ici, dans une autre disposition.

Comment le compilateur y arrive, sur ce produit. Les deux primitives
travaillent sur le graphe de signaux, une fois le programme développé, où
`x * y` est un nœud multiplication à deux feuilles, les deux sliders. Une
graine est reconnue par identité : la feuille `x` *est* la graine 0, la
feuille `y` *est* la graine 1.

`fad` parcourt le graphe des feuilles vers la sortie et attache à chaque
nœud sa valeur et une tangente par graine. La feuille `x` porte
`(x, [1, 0])` : sa dérivée par rapport à elle-même vaut 1, par rapport à
`y` 0 ; la feuille `y` porte `(y, [0, 1])`. À la multiplication, la règle
du produit combine les deux paquets voie par voie, `d(uv) = du·v + u·dv` :

```text
voie 0 (d/dx) :  1·y + x·0  =  y
voie 1 (d/dy) :  0·y + x·1  =  x
```

le nœud porte donc `(x·y, [y, x])`, les trois sorties de `fad`. Les `·0`
et `·1` ne survivent pas : le simplificateur les replie, et le code généré
calcule `x * y` puis recopie `y` et `x` vers les sorties tangentes — rien
n'est dérivé à l'exécution, la dérivée est un programme.

`rad` parcourt le graphe dans l'autre sens. La sortie reçoit l'adjoint 1
(la dérivée de la sortie par rapport à elle-même) ; la multiplication
transmet à chaque facteur l'adjoint multiplié par l'*autre* facteur, `1·y`
à `x` et `1·x` à `y` ; une graine accumule ce qui lui parvient. Le gradient
vaut encore `[y, x]`, obtenu en une passe sur le graphe quel que soit le
nombre de graines, là où `fad` a transporté une voie par graine à travers
chaque nœud. Sur un produit les deux coûts sont les mêmes ; sur une perte à
beaucoup de paramètres et un graphe profond, la section 4.1 montre ce qui
change.

Avec `x = 2` et `y = 3` : `6, 3, 2`, deux fois.

Les graines sont les signaux que vous listez ; pour une perte à `N`
paramètres, un appel donne les `N` dérivées.

Une règle à garder en tête : **un signal que vous mettez en graine devient
une inconnue à part entière, et le compilateur oublie comment il a été
calculé.** `fad(x + y, (x + y, x, y))` est lu comme un corps `u` à trois
inconnues `u`, `x`, `y`, et donne `1, 0, 0` : `u` dépend de `u`, pas de `x`
ni de `y`. Cet oubli est ce qui fait marcher les boucles d'apprentissage de
ce tutoriel : dans `fad(loss, prev)`, `prev` est la valeur courante du
paramètre, calculée par la récursion à partir des pas précédents, et la
dérivée ne doit pas remonter cet historique. Posez donc une question à la
fois. Pour dériver par rapport à `x` et `y`, mettez `(x, y)` en graines, ce
qui donne `1, 1`. Pour dériver par rapport à la quantité `x + y`, mettez-la
seule en graine. Lister les trois mélange les deux questions.

L'essentiel de ce tutoriel
utilise `fad` ; `rad` revient à la section 4.1 (beaucoup de paramètres), à la
section 10 (en temps réel dans le graphe, puis vers un hôte) et à la section
11.4 (cadencé).

## 3. La même boucle avec la bibliothèque

La bibliothèque empaquette la boucle de la section 1 sous le nom
`descend_1D` : on lui donne la perte comme fonction du paramètre, un **moteur**
qui transforme un gradient en pas, des bornes, une valeur initiale et un
signal de remise à zéro, et elle renvoie le paramètre appris :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise;
target = 0.7 * x;
loss(g) = op.mse(g * x, target);
g = op.descend_1D(loss, op.adam_g(0.002, 0.9, 0.999, 1e-8), -4.0, 4.0, 0.0, 0.0);
process = g, target - g * x;
```

Exécutez avec `-n 3000 --every 500` : `g` vaut `0,546, 0,685, 0,6998,
0,699999, 0,700000` à 500, 1 000, 1 500, 2 000, 2 500 échantillons, et la
seconde sortie, le résidu, tend vers zéro avec lui.

Trois choses ont changé par rapport à la section 1 :

- `op.mse(y, t)` est l'erreur quadratique ; la bibliothèque a d'autres pertes
  (section 7) ;
- `op.adam_g(lr, 0.9, 0.999, 1e-8)` est **Adam**, le moteur par défaut de
  l'apprentissage profond. Au lieu d'avancer de `lr * gradient`, il tient une
  moyenne courante du gradient (le moment) et de son carré, et avance de
  `lr * moyenne / sqrt(moyenne des carrés)` : la taille du pas est d'environ
  `lr` quelle que soit l'échelle du gradient. Là où la descente nue demande un
  `lr` réglé sur les unités du problème, Adam demande un `lr` réglé sur la
  vitesse à laquelle on veut bouger — ici 0,002 par échantillon ;
- les quatre derniers arguments sont les bornes `[-4, 4]`, la valeur initiale
  `0` et un signal de remise à zéro (`0` ici ; un `button("reset")` convient).

Les moteurs sont appliqués partiellement : `op.adam_g(0.002, 0.9, 0.999, 1e-8)`
est une fonction d'un argument restant, le gradient, avec lequel la boucle
l'appelle. Les autres moteurs de gradient ont la même forme : `op.sgd_g(lr)`,
`op.momentum_g(lr, 0.9)`, `op.rmsprop_g(lr, 0.999, 1e-8)`,
`op.lion_g(lr, 0.9, 0.99)`.

## 4. Un filtre : moindres carrés et normalisation

Maintenant un paramètre à l'intérieur d'une récursion : le pôle d'un filtre à
un pôle `y[n] = x[n] + p y[n-1]`. Deux nouveautés. Le modèle a de la mémoire,
donc la dérivée de sa sortie par rapport à `p` dépend de tout le passé — `fad`
s'en charge en transportant la dérivée avec l'état, vous n'avez pas à y penser.
Et nous passons à la seconde famille de boucles de la bibliothèque, `lsq_1D`,
qui différencie le **modèle** plutôt que la perte :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
onepole(p, sig) = sig : + ~ *(p);
x = no.noise;
target = onepole(0.6, x);
p = op.lsq_1D(onepole, op.nlms(0.01, 1e-6, 0.99), -0.99, 0.99, 0.0, 0.0, target, x);
process = p, target - onepole(p, x);
```

`lsq_1D(mdl, moteur, lo, hi, init, reset, cible, x)` prend le modèle comme
fonction `mdl(p, x)`, et la cible et l'entrée comme signaux ; la perte est
l'erreur quadratique. Ses moteurs reçoivent deux nombres au lieu d'un : le
résidu `r = modèle - cible` et la **sensibilité** `j = d(modèle)/dp`. Les
garder séparés permet **NLMS**, le LMS normalisé : le pas `mu * r * j` est
divisé par la puissance lissée de `j`, donc il ne dépend pas du niveau de
l'entrée.

Exécutez avec `-n 4000 --every 500` : `p` vaut `0,600013` à 500 échantillons et
`0,600000` à partir de 2 000.

Pourquoi la normalisation compte : avec un pas `op.lms(0.02)` nu réglé pour une
entrée de niveau 1, le même FIR à 3 coefficients converge parfaitement au
niveau 1, est cent fois trop lent au niveau 0,1 et bute sur ses bornes au
niveau 10 ; avec `op.nlms(0.02, 1e-6, 0.99)` il converge à l'identique aux
trois niveaux. Les niveaux audio varient de 40 dB dans une session :
normalisez.

### 4.1 Beaucoup de coefficients : boucles à bus et mode inverse

La section 4 a appris un coefficient avec `lsq_1D`. La bibliothèque a la
même boucle pour deux à cinq paramètres, `lsq_2D` à `lsq_5D` (et
`descend_2D` à `descend_5D`, perte d'abord), chaque paramètre passé comme
son propre argument avec son moteur et ses bornes — la section 5 utilise
`descend_2D` ainsi, la section 6 `descend_5D`. Cette forme s'arrête à cinq. Pour seize coefficients de
FIR, la bibliothèque porte les paramètres par un *bus* et applique un
moteur et une paire de bornes à tous : `lsq_N_fad(N, mdl, moteur, lo, hi, init,
reset, cible, x)`, et son pendant perte d'abord `descend_N_fad`, que cet exemple
utilise dans sa variante `rad`. Le modèle devient un bloc dont les `N`
premières entrées sont les coefficients :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
N = 16;
x = no.noise;
taps = x <: par(i, N, @(i));
fir(h) = (h, taps) : ro.interleave(N, 2) : par(i, N, *) :> _;
h_star(i) = sin(0.5 * i) * exp(-0.2 * i);
target = fir(par(i, N, h_star(i)));
fir_loss = fir(si.bus(N)) : sq_err with { sq_err(y) = op.mse(y, target); };
h = op.descend_N_rad(N, fir_loss, op.sgd_g(0.02), -2.0, 2.0, 0.0, 0.0);
process = target - fir(h);
```

`descend_N_rad` est `descend_N_fad` avec `rad` à la place de `fad` : un balayage
inverse par échantillon donne les seize gradients, là où le mode direct
transporte seize tangentes. Exécutez avec `-n 1000 --quiet`, puis `-n 2000
--skip 1000 --quiet`, puis `-n 3000 --skip 2000 --quiet` : le résidu vaut rms
`0,10`, `2e-7`, puis `0`. Exécutez les deux boucles (`op.descend_N_fad` est
l'autre) : les résidus sont le même signal à l'arrondi près, et les
programmes compilés ne le sont pas — 1 182 instructions d'interpréteur contre 3 777, 0,04 s
contre 0,10 s pour 200 000 échantillons ; 4 129 contre 28 891 et 0,13 s
contre 1,32 s à 64 coefficients. La sensibilité d'un coefficient de FIR est
son entrée retardée, donc les deux boucles calculent le même gradient. Là où
elles diffèrent, c'est un modèle avec une récursion entre les paramètres et la
sortie : un gradient consommé dans une boucle ne peut pas attendre la fin du
bloc, donc `rad` ne voit qu'un échantillon et renvoie le *terme direct*,
l'état passé tenu fixe (`2 r y[n-1]` pour le filtre à un pôle ci-dessus), là
où `fad` transporte la dérivée à travers la récursion. Le terme direct est le
gradient de la régression pseudo-linéaire du filtrage adaptatif IIR, moins
cher et convergent sous une condition de positivité sur le modèle ; celui de
`fad` est le gradient de l'erreur de prédiction récursive, la direction de
descente exacte (section 4.7 de la synthèse). La règle : beaucoup de
paramètres et un modèle sans récursion, `_rad` ; une récursion à apprendre,
`fad`.

Deux détails du programme. `fir(si.bus(N))` est le modèle appliqué à seize
entrées ouvertes, le bloc qu'attend une boucle à bus. Et la perte nomme son
entrée (`sq_err(y)`) au lieu d'écrire `op.mse(_, target)` : un `_` libre est
dupliqué partout où l'argument est utilisé, donc `(_ - t) * (_ - t)` serait
un bloc à deux entrées et `:>` répartirait les coefficients entre elles — la
boucle n'apprend alors rien, et rien ne prévient.

## 5. Deux paramètres d'unités différentes

Identifions un passe-bas résonant : cible `fi.resonlp(1200, 2.0)`, modèle
`fi.resonlp(f, q)`, départ à `(1000, 1.0)`. La fréquence est en hertz, le
facteur de qualité est sans unité. C'est le moment où les débutants perdent une
journée ; regardez ce qui se passe avec une seule vitesse d'apprentissage.

### 5.1 Une vitesse pour les deux : le problème d'échelle

Lion est un moteur qui avance d'exactement `±lr` dans la direction du signe de
son moment, quelle que soit l'amplitude du gradient — un bon défaut quand les
paramètres ont des unités différentes, à condition que `lr` ait un sens pour
chacun :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise;
target = x : fi.resonlp(1200.0, 2.0, 1.0);
loss(f, q) = op.mse(x : fi.resonlp(f, q, 1.0), target);
lion = op.lion_g(0.001, 0.9, 0.99);
learned = op.descend_2D(loss, lion, lion, 20.0, 20000.0, 0.1, 10.0, 1000.0, 1.0, 0.0);
process = learned;
```

Exécutez avec `-n 100000 --every 10000` : `q` atteint 2,0, mais `f` bouge de
0,001 Hz par échantillon — 1 Hz tous les 1 000 échantillons — et en est encore
à 1 090 Hz après 100 000 échantillons. Un pas correct pour `q` est absurdement
petit pour `f`. Deux remèdes suivent ; les deux valent d'être connus.

### 5.2 Premier remède : apprendre dans un domaine où les pas ont un sens

Apprendre `u = log(f)` au lieu de `f`. Un pas de 0,001 sur `u` est une
variation de fréquence de 0,1 %, une quantité de même nature qu'un pas de 0,001
sur `q`. Le modèle applique simplement `exp` :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise;
target = x : fi.resonlp(1200.0, 2.0, 1.0);
loss(u, q) = op.mse(x : fi.resonlp(exp(u), q, 1.0), target);
lion = op.lion_g(op.lr_exp(0.001, 0.00001, 20000.0), 0.9, 0.99);
learned = op.descend_2D(loss, lion, lion, log(20.0), log(20000.0), 0.1, 10.0, log(1000.0), 1.0, 0.0);
u = learned : _, !;
q = learned : !, _;
process = exp(u), q;
```

`op.lr_exp(0.001, 0.00001, 20000)` est un **schedule** de vitesse
d'apprentissage : elle décroît exponentiellement de 0,001 vers 0,00001 avec une
constante de temps de 20 000 échantillons, de sorte que la recherche est rapide
au début et calme à la fin. Les vitesses d'apprentissage sont des signaux ; un
schedule se passe là où on mettrait une constante.

Exécutez avec `-n 30000 --every 10000` : le couple s'approche de
`(1200, 2,0)` en 10 000 échantillons, puis oscille autour de quelques pour
cent, la gigue résiduelle que laisse le pas fixe de Lion. Les valeurs
affichées sont des échantillons isolés de cette gigue ; lisez plutôt des
moyennes. Avec `--skip 20000 --quiet`, le `dc` de chaque colonne est sa
moyenne sur les 10 000 derniers échantillons, `1199,0` et `1,993`, et le
`peak` de la fréquence, `1275`, dit jusqu'où s'écarte un échantillon.

### 5.3 Second remède : laisser l'algorithme trouver les échelles

`lm_2D` est une boucle de **Gauss-Newton** amortie, la forme récursive de la
méthode que l'identification de systèmes utilise depuis des décennies. Elle
construit une matrice 2×2 à partir des sensibilités des deux paramètres, qui
encode à quel point chacun affecte la sortie et comment ils interagissent, et
résout pour obtenir le pas. Pas de vitesse par paramètre : un gain `mu`, un
amortissement `lambda`, un facteur d'oubli `a` :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise;
target = x : fi.resonlp(1200.0, 2.0, 1.0);
mdl(f, q, sig) = sig : fi.resonlp(f, q, 1.0);
process = op.lm_2D(mdl, 0.01, 0.1, 0.99, 20.0, 20000.0, 0.1, 10.0, 1000.0, 1.0, 0.0, target, x);
```

Exécutez avec `-n 30000 --every 5000` : `(1200,000000, 2,000000)` à 5 000
échantillons, et ça y reste. Règle pratique pour ses réglages : `mu = 1 - a`,
`lambda = 0,1`, `a` entre 0,99 et 0,999. `lm_3D` fait de même pour trois
paramètres.

## 6. Stabilité : le biquad à cinq coefficients

Un biquad a trois coefficients de zéros `b0, b1, b2` et deux coefficients de
pôles `a1, a2`. Les pôles sont dangereux : hors de la région `|a2| < 1`,
`|a1| < 1 + a2` le filtre est instable, et une fois qu'il a explosé aucun
optimiseur ne s'en remet. Borner `a1` et `a2` à un rectangle ne suffit pas,
parce que la région stable est un triangle. Essayez : apprenez `(a1, a2)`
directement avec des bornes rectangulaires, en partant de `(1,9, -0,5)` — dans
le rectangle, hors du triangle — et, côte à côte, apprenez deux **coefficients
de réflexion** `k1, k2 dans (-1, 1)` que la bibliothèque transforme en
`a1 = k1 (1 + k2)`, `a2 = k2`. Cette transformation couvre exactement le
triangle : tout point de la boîte `(k1, k2)` est un filtre stable :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.pink_noise;
target = fi.tf2(0.1, 0.2, 0.1, -1.0, 0.4, x);
adam = op.adam_g(0.001, 0.9, 0.999, 1e-8);
// (a) a1, a2 appris directement, bornes rectangulaires, départ dans les bornes mais hors du triangle de stabilité
loss_raw(b0, b1, b2, a1, a2) = op.mse(fi.tf2(b0, b1, b2, a1, a2, x), target);
raw = op.descend_5D(loss_raw, adam, adam, adam, adam, adam,
                    -2, 2, -2, 2, -2, 2, -1.92, 1.92, -0.92, 0.92,
                    0, 0, 0, 1.9, -0.5, 0);
// (b) coefficients de réflexion : tout point de la boîte est un filtre stable
loss_k(b0, b1, b2, k1, k2) = op.mse(fi.tf2(b0, b1, b2, a1, a2, x), target)
with { a1 = op.poles_from_reflection(k1, k2) : _, !; a2 = op.poles_from_reflection(k1, k2) : !, _; };
kk = op.descend_5D(loss_k, adam, adam, adam, adam, adam,
                   -2, 2, -2, 2, -2, 2, -0.999, 0.999, -0.999, 0.999,
                   0, 0, 0, 0.95, -0.5, 0);
r4 = raw : !, !, !, _, !;
k1 = kk : !, !, !, _, !;
k2 = kk : !, !, !, !, _;
process = r4, op.poles_from_reflection(k1, k2);
```

Exécutez avec `-n 200000 --every 20000` : le `a1` brut (première sortie) est
collé à sa borne `1,92` dès les premières trames — le filtre a explosé et le
gradient n'a plus de sens — tandis que la forme en réflexion (deuxième et
troisième sorties) atteint `(-0,999, 0,3999)` pour une cible de `(-1,0, 0,4)`
après 60 000 échantillons.

Notez les deux idiomes Faust dans `loss_k` : il n'y a pas de destructuration,
donc les deux sorties de `poles_from_reflection` sont projetées avec `: _, !`
et `: !, _` ; et une expression à cinq sorties appliquée à une fonction à cinq
arguments est une application partielle, pas un étalement, donc les
coefficients sont projetés un par un.

L'exemple complet, avec une cible contrôlée par l'utilisateur, un bouton de
remise à zéro et une seule vitesse Lion sur un schedule exponentiel, est la
section 4 de [docs/fad-rad-synthesis-fr.md](../docs/fad-rad-synthesis-fr.md) :
les cinq coefficients arrivent à moins de `1e-5` de la cible après 300 000
échantillons.

## 7. La perte vous appartient

Avec `descend_ND`, la perte est n'importe quelle fonction Faust des
paramètres. Deux situations où l'erreur quadratique est la mauvaise perte :

### 7.1 Valeurs aberrantes

Ajoutez des impulsions de `±20` tous les 97 échantillons à une cible
d'amplitude 0,7, et apprenez le gain à travers `mse` et à travers `logcosh`,
une perte quadratique près de zéro et linéaire au loin, dont le gradient est
donc borné :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise;
spike = float((ba.time % 97) == 0) * 20.0 * op.sgn(x');
target = 0.7 * x + spike;
g_mse = op.descend_1D(\(g).(op.mse(g * x, target)), op.sgd_g(0.01), -4, 4, 0, 0);
g_robust = op.descend_1D(\(g).(op.logcosh(g * x, target)), op.sgd_g(0.01), -4, 4, 0, 0);
process = g_mse, g_robust;
```

Exécutez avec `-n 40000 --every 5000` : le gain `mse` erre entre 0,49 et 0,88,
secoué par chaque impulsion ; le gain `logcosh` reste dans 0,69–0,71.
`op.pseudo_huber(delta, y, t)` est l'autre perte robuste, avec une échelle de
transition explicite.

### 7.2 Apparier un son, pas une forme d'onde

L'erreur échantillon par échantillon suppose que le modèle et la cible voient
la *même* excitation. Souvent ce n'est pas le cas : on veut que le modèle
*sonne* comme la cible, pas qu'il reproduise sa forme d'onde. Comparer des
puissances lissées ignore la phase. Ici la cible est un passe-bas à 800 Hz sur
un bruit, le modèle un passe-bas sur un bruit indépendant, la perte compare les
puissances en log, et la coupure est apprise en domaine log avec un SGD nu :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
excitation_a = no.noise;
excitation_b = no.noises(4, 1);   // un générateur de bruit indépendant
target = excitation_a : fi.lowpass(1, 800.0);
loss(u) = op.log_energy_loss(0.999, 1e-9, excitation_b : fi.lowpass(1, exp(u)), target);
u = op.descend_1D(loss, op.sgd_g(0.00005), log(20.0), log(10000.0), log(3000.0), 0.0);
process = exp(u), exp(op.polyak(0.9999, u));
```

Exécutez avec `-n 400000 --every 50000` : la coupure descend de 3 000 Hz et se
stabilise entre 770 et 850 Hz — une gigue qui vient de l'estimation d'une
puissance sur environ 1 000 échantillons de bruit. `op.polyak(0.9999, u)` est
une lecture lissée du paramètre pour le chemin audible. Avec `mse` sur cette
paire de signaux, la coupure resterait bloquée sur la borne de 20 Hz : il n'y a
rien à apprendre d'une forme d'onde qu'on ne peut pas reproduire.

Deux règles que cet exemple enseigne :

- une perte bâtie sur un lissage (`energy_loss`, `log_energy_loss`) voit le
  monde avec un retard d'environ `1 / (1 - a)` échantillons ; l'optimiseur doit
  être plus lent que cela, sinon la boucle oscille — d'où `lr = 5e-5` ici ;
- sur une perte bruitée, préférez le SGD à Adam : le pas du SGD suit
  l'amplitude du gradient et s'éteint près de l'optimum, celui d'Adam vaut
  toujours environ `lr`, ce qui devient une marche aléatoire.

## 8. Hygiène : schedules, gating, lecture, remise à zéro

Les signaux réels s'arrêtent et repartent. Un optimiseur qui continue
d'apprendre dans le silence dérive sur le bruit ; un qui ne ralentit jamais
gigue indéfiniment. Cet exemple assemble les outils : le signal est présent la
moitié du temps, un petit bruit de mesure est ajouté, l'apprentissage est
conditionné à la puissance d'entrée, la vitesse décroît, la lecture est
moyennée, et un bouton remet le paramètre à zéro :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
present = float((ba.time % 20000) < 10000);        // signal présent la moitié du temps
x = no.noise * present;
target = 0.7 * x + 0.001 * no.noises(4, 2);       // plus un bruit de mesure
loss(g) = op.mse(g * x, target);
vad = op.ema(0.99, x * x) > 0.001;                 // n'apprendre que s'il y a du signal
lr = op.lr_exp(0.02, 0.001, 20000.0);
upd(grad) = op.sgd_g(lr, op.gate_g(vad, grad));
g = op.descend_1D(loss, upd, -4, 4, 0, button("reset"));
process = g, op.polyak(0.999, g), lr;
```

Exécutez avec `-n 80000 --every 10000` : `g` vaut `0,69994` après 10 000
échantillons et reste à `±6e-5` de 0,7 ensuite ; la troisième sortie montre la
vitesse passer de 0,02 à 0,0016. `upd` montre comment le conditionnement se
compose : c'est une fonction ordinaire du gradient, bâtie avec des briques de
la bibliothèque, passée comme moteur.

`gate_g` met le gradient à zéro mais le calcule quand même, et le modèle
qui porte les tangentes tourne aussi. Pour cesser de payer l'apprentissage
une fois les paramètres stabilisés, mettre toute la boucle dans un
`ondemand` dont un critère de convergence coupe l'horloge : la section 7,
« Deux phases : apprendre, puis servir », de
[optimizers-overview-fr.md](optimizers-overview-fr.md) montre le motif et le
mesure sur une réverbération : une fois l'apprentissage arrêté, le programme
tourne huit à vingt-cinq fois plus vite que pendant (23 fois le temps réel
en apprenant, 196 après la bascule, 572 les coefficients hissés).

## 9. Résoudre plutôt qu'apprendre : Newton

La même mécanique de dérivée résout des équations. Les modèles analogiques
virtuels en sont pleins d'implicites — la sortie d'une boucle de rétroaction
saturante dépend d'elle-même : `y = tanh(x - fb * y)`. La [méthode de
Newton](https://fr.wikipedia.org/wiki/M%C3%A9thode_de_Newton) trouve `y` en
quelques pas, `y <- y - F(y) / F'(y)`, chacun demandant le résidu
`F(y) = y - tanh(x - fb y)` et sa dérivée `F'(y)` ; un `fad` donne les deux, et
`op.newton(N, F, y0)` déroule `N` pas :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
fb = 2.0;
// saturateur implicite : y = tanh(x - fb * y), résolu en y à chaque échantillon
residual(x, y) = y - ma.tanh(x - fb * y);
solve(x) = op.newton(5, residual(x), 0.0);
process(x) = solve(x), residual(x, solve(x));
```

Exécutez avec `--in sine:220 -n 2000 --skip 1000 --quiet` : la première sortie
est le signal résolu (crête 0,33 pour une sinusoïde unité, la rétroaction le
compresse), la seconde est le résidu de la solution — `0` à la précision
numérique à chaque trame. C'est la brique de base des filtres à rétroaction
sans délai et des écrêteurs à diodes.

## 10. Le mode inverse en temps réel, puis vers un hôte : `rad`

`rad` a été présenté à la section 2 comme l'autre disposition des mêmes
nombres, et utilisé à la section 4.1 à travers `descend_N_rad`. Cette section
l'écrit à la main dans le graphe, comme la section 1 l'a fait pour `fad`,
puis le met dans deux programmes qui apprennent en temps réel, et finit par
l'usage où il ne fait que produire des gradients pour un hôte. La règle de la
section 4.1 tient partout : un `rad` consommé dans le graphe ne voit qu'un
échantillon, ce qui est exact pour un modèle sans récursion entre les
paramètres et la sortie, et ne donne que le terme direct sinon.

### 10.1 Trois coefficients, un seul balayage

Un FIR à trois coefficients appris à la main, comme le gain de la section 1,
mais avec un `rad` pour les trois gradients au lieu de trois `fad` :

```faust
import("stdfaust.lib");
x = no.noise;
target = 0.5 * x + 0.3 * x' - 0.2 * x'';
lr = 0.02;
model(h0, h1, h2) = h0 * x + h1 * x' + h2 * x'';
loss(h0, h1, h2) = (model(h0, h1, h2) - target) * (model(h0, h1, h2) - target);
step(h0, h1, h2) = h0 - lr * g0, h1 - lr * g1, h2 - lr * g2
with {
    grads = rad(loss(h0, h1, h2), (h0, h1, h2)) : !, _, _, _;   // un balayage, trois gradients
    g0 = grads : _, !, !;
    g1 = grads : !, _, !;
    g2 = grads : !, !, _;
};
taps = step ~ (_, _, _);
process = taps, target - (taps : model);
```

Exécutez avec `-n 3000 --every 500` : les coefficients valent
`0,4995, 0,2997, −0,1999` à 500 échantillons, `0,5, 0,3, −0,2` à `1e-6` près à
1 000, exactement ensuite, et le résidu est nul. `rad(loss, (h0, h1, h2))`
renvoie quatre signaux, la perte puis les trois gradients ; `: !, _, _, _`
jette la perte. Les trois projections de `grads` ne coûtent qu'un balayage :
le compilateur partage l'expression. Comparez avec la section 1 : le `fad`
d'une perte à `N` paramètres se lit `fad(loss, (h0, h1, h2))` aussi, avec la
même sortie ici ; la différence est dans le code produit, un balayage inverse
contre trois tangentes transportées, et elle croît avec `N`.

### 10.2 Un effet adaptatif : l'annuleur d'écho

Le signal distant d'une conférence part dans un haut-parleur ; le microphone
capte son écho à travers la pièce. L'annuleur apprend une réplique FIR de la
réponse de la pièce et la soustrait du signal du microphone, c'est l'annuleur
NLMS de tout système de conférence. Ici la pièce est une réponse synthétique
à 64 coefficients, et la boucle est `lsq_N_rad`, la version inverse de la
boucle à bus de la section 4.1 avec le moteur `nlms` :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
N = 64;
far = no.noise;
room(i) = sin(1.7 * i + 0.3) * exp(-i / 12.0);
fir = si.bus(N), (_ <: par(i, N, @(i))) : ro.interleave(N, 2) : par(i, N, *) :> _;
mic = (par(i, N, room(i)), far) : fir;
h = op.lsq_N_rad(N, fir, op.nlms(0.01, 0.000001, 0.99), -2.0, 2.0, 0.0, 0.0, mic, far);
residual = mic - ((h, far) : fir);
process = residual, mic;
```

Exécutez avec `-n 4000 --quiet`, puis par fenêtres de 1 000 échantillons
(`--skip 1000 -n 2000`, etc.) : le résidu part au niveau de l'écho, rms `2,6`
sur la première fenêtre avec une pointe transitoire à 25 pendant que les
coefficients dépassent, tombe à `1,4e-4` sur la deuxième, `2e-8` sur la
troisième et `0` ensuite, un rehaussement de l'affaiblissement d'écho au-delà
de 100 dB sur cette pièce sans bruit. La sensibilité de la sortie du FIR au
coefficient `i` est l'échantillon distant retardé `x[n − i]` : 64
sensibilités, une sortie, ce que le mode inverse donne en un balayage par
échantillon là où `lsq_N_fad` transporterait 64 tangentes. Le FIR n'a pas de
récursion vis-à-vis des coefficients, donc l'horizon d'un échantillon ne
perd rien. `mu = 0,01` : avec 64 coefficients qui partagent le pas, c'est la
borne de stabilité du NLMS (`mu < 2/N` dans ces unités) qui le fixe. À
essayer : faire dépendre `room` d'un slider et le changer en cours de route,
l'annuleur reconverge ; ajouter un locuteur proche au microphone, les
coefficients dérivent, c'est le problème de la double parole, et la réponse
classique est de conditionner la mise à jour avec `gate_g`.

### 10.3 Un petit réseau de neurones dans la boucle

Le mode inverse est le mode des réseaux de neurones : une perte scalaire,
beaucoup de paramètres, l'adjoint qui remonte de la sortie vers chaque unité.
Un réseau à une couche cachée de quatre unités `tanh`, treize paramètres,
apprend dans le graphe à imiter un soft clipper, la modélisation neuronale
d'ampli au plus petit :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
H = 4;
x = no.noise;
target = 0.8 * ma.tanh(3.0 * x) + 0.1 * x;
w1_0(j) = 1.0 + 0.5 * j;
b1_0(j) = -0.6 + 0.4 * j;
unit(j, w, b) = ma.tanh((w + w1_0(j)) * x + b + b1_0(j));
// le réseau comme bloc de ses 13 paramètres : (w1 x 4, b1 x 4, w2 x 4, b2)
hidden = (si.bus(H), si.bus(H)) : ro.interleave(H, 2) : par(j, H, (_, _ : unit(j)));
net = (hidden, si.bus(H), _) : ((ro.interleave(H, 2) : par(j, H, *) :> _), _) : +;
net_loss = net : sq_err with { sq_err(y) = op.mse(y, target); };
p = op.descend_N_rad(3 * H + 1, net_loss, op.adam_g(0.003, 0.9, 0.999, 1e-8), -4.0, 4.0, 0.0, 0.0);
process = target - (p : net), target;
```

Exécutez avec `-n 2000 --quiet` puis `-n 20000 --skip 16000 --quiet` : le
résidu tombe de rms `0,105` sur les 2 000 premiers échantillons (la fonction
initiale des décalages est 17 dB sous la cible) à `0,0037` sur les 4 000
derniers, 46 dB sous la cible. `descend_N_rad(13, net_loss, adam, …)` dérive
`mse(net(p), cible)` par un balayage inverse par échantillon pour les treize
gradients ; Adam est partagé par les treize (une expression de moteur, un
état par paramètre), parce que les unités ont des sensibilités différentes
et qu'il les égalise. Un détail qui n'est pas de la différenciation : une
boucle à bus démarre tous les paramètres à la même valeur, ce qui laisserait
les quatre unités identiques à jamais ; le modèle ajoute des décalages fixes
et distincts `w1_0`, `b1_0` aux poids appris, et les paramètres sont appris
depuis zéro autour de cette initialisation. Retirez-les et les unités
s'effondrent l'une sur l'autre. Le réseau est sans état, donc une cible avec
mémoire, un un-pôle après le clipper, lui échappe : donnez `x` et `x'` aux
unités, ou ajoutez un un-pôle appris après `net`.

### 10.4 Remettre les gradients à un hôte

Parfois le programme doit seulement *produire* des dérivées, et un hôte (un
plugin, un script Python, un banc de test) se charge de l'accumulation et de
la mise à jour — par exemple pour entraîner sur un lot d'enregistrements
plutôt que sur le signal vivant :

```faust
gain = hslider("gain", 1.0, -4.0, 4.0, 0.001);
bias = hslider("bias", 0.0, -4.0, 4.0, 0.001);
process = rad(gain * _ + bias, (gain, bias));
```

Exécutez avec `--in sine:220 -n 5` : trois sorties, `[gain * x + bias, x, 1]`
— la sortie et ses deux gradients. L'hôte les lit, forme le gradient de la
perte (`2 * (out - cible) * d/dgain`, sommé sur un bloc), et réécrit les
sliders. [docs/rad-usage-en.md](../docs/rad-usage-en.md) donne la boucle
complète en Rust, y compris un filtre coupe-bande adaptatif. En sortie
publique, `rad` travaille bloc par bloc à travers les délais et les
récursions : le balayage remonte le bloc `compute` courant, la dérivée remise
à zéro à sa fin, et les voies de gradient sont des contributions par
échantillon que l'hôte somme. C'est la différence avec les trois programmes
précédents : consommé dans le graphe, `rad` ne voit qu'un échantillon ; sorti
vers l'hôte, il traverse la récursion sur tout le bloc, et la somme d'une
voie est le gradient exact de la perte du bloc, ce que l'exemple 6 de
[ddsp-examples-fr.md](ddsp-examples-fr.md) vérifie par différences finies sur
un résonateur.

Puisque la boucle est celle de l'hôte, faustprobe peut jouer l'hôte. Donnez
une cible au programme et placez la perte devant les voies de gradient :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
gain = hslider("gain", 1.0, -4.0, 4.0, 0.001);
bias = hslider("bias", 0.0, -4.0, 4.0, 0.001);
x = no.noise;
target = 0.5 * x - 0.25;          // les valeurs que l'hôte doit trouver
loss = op.mse(gain * x + bias, target);
process = rad(loss, (gain, bias));
```

Exécutez avec `--block 256 --train gain,bias --lr 0.05 --blocks 100 --every
20 --fd-check` : les premières lignes comparent chaque voie de gradient,
sommée sur un bloc, à une différence finie de la voie de perte (erreur
relative `2e-13` ici) ; puis une ligne CSV tous les 20 blocs avec la perte
moyenne du bloc et les deux contrôles après le pas, de `(0,363, -0,223)` au
bloc 20 à `(0,5013, -0,2511)` au bloc 100, la perte de `0,15` à `1,2e-6` ;
avec `--optimizer sgd --lr 0.5` le couple est exact au bloc 100. À chaque
bloc, faustprobe écrit les contrôles, calcule le bloc, moyenne les voies,
avance par Adam ou SGD et garde les contrôles dans leur plage — la boucle
qu'un hôte écrit, décrite à la section 13 de
[docs/faustprobe-user-guide-en.md](../docs/faustprobe-user-guide-en.md),
avec `--in file:` et `--reset-per-block` pour une cible enregistrée rejouée
depuis un état vierge à chaque bloc.

### 10.5 À travers le temps : ce que voit le balayage par bloc

La section 4.1 disait qu'à l'intérieur d'une boucle `rad` renvoie le *terme
direct*, et la section 10.4 que, remis à l'hôte, il traverse la récursion
sur le bloc. Un pôle rend les deux visibles. La cible est `onepole(0.9, x)`,
le modèle le même filtre avec `r` en slider ; la seconde sortie est le terme
direct écrit à la main, le gradient avec `y[n-1]` tenu fixe :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
r = hslider("r", 0.3, -0.99, 0.99, 0.001);
x = no.noise;
onepole(c, s) = s : + ~ *(c);          // y[n] = s[n] + c * y[n-1]
target = onepole(0.9, x);
y = onepole(r, x);
loss = op.mse(y, target);
direct = 2.0 * (y - target) * y';      // le gradient avec y[n-1] tenu fixe
process = rad(loss, r), direct;
```

Exécutez avec `--block 256 -n 256 --quiet` : `dc` fois 256 est la somme
d'une voie sur le bloc, `-172,9` pour la voie `rad` et `-117,2` pour le
terme direct. Puis `--block 256 --train r --blocks 1 --fd-check` : la
différence finie de la perte du bloc vaut `-172,9`, à `1e-6` près de la voie
`rad`. La voie est le gradient exact de la perte du bloc, ce qui n'est
possible que si le balayage est repassé par `y[n-1]` à chaque échantillon :
c'est la rétropropagation à travers le temps (BPTT), la dérivée de la sortie
du bloc par rapport à `r` à travers chaque état passé. Le terme direct en
manque un tiers, la part qui vient de ce que `y[n-1]` dépend lui-même de `r`.

L'horizon est le bloc. À sa fin le balayage part d'un adjoint nul, donc ce
que les états d'avant le bloc doivent à `r` n'est pas compté : BPTT
tronquée, le bloc étant la troncature. La constante de temps du pôle est
`1 / (1 - 0,9) = 10` échantillons et un bloc de 16 la couvre : `--block 16
--train r --lr 0.01 --blocks 800 --every 200` donne `0,8964, 0,900005,
0,900001, 0,900000`. Avec `--block 1` le balayage ne voit qu'un échantillon,
la voie *est* le terme direct, et la même boucle ne se pose jamais : après
3 200 pas `r` oscille entre 0,53 et sa borne 0,99. L'exemple 10 de
[ddsp-examples-fr.md](ddsp-examples-fr.md) est le même mécanisme sur un GRU
à 27 paramètres.

## 11. Apprendre à sa propre cadence : `ondemand`

Jusqu'ici tout tournait une fois par échantillon : le modèle, la dérivée et la
mise à jour. Rien n'oblige la mise à jour à être aussi fréquente. `faust-rs` a
une primitive, `ondemand`, qui n'exécute une sous-expression que lorsqu'une
horloge tire et maintient ses sorties entre deux :

```faust
(horloge, entrées...) : ondemand(corps)
```

`ondemand(corps)` a une entrée de plus que `corps`, l'horloge, en premier. Dans
le corps, le temps est le *temps de tir* : une récursion `~` avance une fois
par tir, un délai dure un tir. C'est exactement ce que veut un optimiseur qui
doit faire un pas par trame. `interleave.lib` (aussi dans `libraries/`)
fournit l'horloge de trame, `il.frame_clock(N)`, qui tire tous les `N`
échantillons, et `il.serialize_in(N)`, qui transforme un flux en les `N`
échantillons parallèles de la trame courante.

### 11.1 Tout l'optimiseur, cadencé

Mettez la boucle de la section 3 dans un bloc qui tire tous les 64
échantillons. Le corps reçoit l'excitation et la cible en entrées et ferme la
perte sur elles :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
il = library("interleave.lib");
x = no.noise;
target = 0.7 * x;
learn(xi, ti) = op.descend_1D(\(g).(op.mse(g * xi, ti)), op.adam_g(0.02, 0.9, 0.999, 1e-8), -4.0, 4.0, 0.0, 0.0);
g = (il.frame_clock(64), x, target) : ondemand(learn);
process = g, target - g * x;
```

Exécutez avec `-n 20000 --every 2000` : `g` vaut `0,630` à 4 000 échantillons,
`0,7097` à 6 000, `0,70005` à 12 000 et `0,7000 ± 1e-6` à la fin — après 312
pas d'optimiseur au lieu de 20 000. Entre deux tirs `g` est maintenu, donc le
modèle `g * x` à cadence audio voit toujours un paramètre valide. Le graphe
`fad`, la partie coûteuse, tourne 64 fois moins souvent ; le prix est que
chaque pas ne voit qu'un échantillon de la trame, d'où `lr = 0,02` plutôt que
`0,002`.

### 11.2 Gradient à cadence audio, mise à jour par trame

Un meilleur usage de la trame : calculer le gradient à chaque échantillon, le
moyenner, et laisser le bloc appliquer un pas par trame. Le bloc reçoit le
paramètre précédent et le gradient moyenné en entrées explicites, et sa sortie
maintenue est rebouclée par `~` :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
il = library("interleave.lib");
N = 64;
x = no.noise;
target = 0.7 * x;
lr = 0.5;
g = learn ~ _
with {
    learn(gprev) = (il.frame_clock(N), gprev, gavg) : ondemand(step)
    with {
        grad = fad(op.mse(gprev * x, target), gprev) : !, _;   // cadence audio
        gavg = op.ema(1.0 - 1.0 / N, grad);                     // moyenné sur ~N échantillons
        step(gp, ga) = op.clip(-4.0, 4.0, gp - lr * ga);        // une fois par trame
    };
};
process = g, target - g * x;
```

Exécutez avec `-n 20000 --every 2000` : `0,700000` dès 4 000 échantillons. Rien
n'est perdu à moyenner : le pas par trame voit le gradient moyen de la trame,
ce que voit un pas par lot dans un framework d'entraînement. Notez la forme :
la graine `gprev` et le `fad` sont hors du bloc, la mise à jour dedans, et les
deux ne communiquent que par les entrées du bloc et sa sortie maintenue.

La bibliothèque empaquette ce motif sous le nom `descend_1D_clocked` (et
`2D` … `5D`) : mêmes arguments que `descend_1D`, l'horloge en premier. Elle
moyenne le gradient avec `op.frame_mean`, une moyenne exacte sur la trame
remise à zéro par l'horloge, garde le paramètre à `init` jusqu'au premier tir,
et verrouille un reset plus court qu'une trame jusqu'au tir suivant :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
il = library("interleave.lib");
x = no.noise;
target = 0.7 * x;
loss(g) = op.mse(g * x, target);
g = op.descend_1D_clocked(il.frame_clock(64), loss, op.sgd_g(0.5), -4.0, 4.0, 0.0, 0.0);
process = g, target - g * x;
```

Exécutez avec `-n 20000 --every 2000` : `0,700000` dès 4 000 échantillons, comme
la version écrite à la main. Le moteur tourne en temps de tir, donc un Adam ou
un schedule donné ici compte des trames, pas des échantillons : sur le filtre
résonant de la section 5, `op.descend_2D_clocked(il.frame_clock(64), loss, adam, adam, ...)`
avec `adam = op.adam_g(0.02, 0.9, 0.999, 1e-8)` sur `(log f, q)` atteint
`(1200,2, 1,996)` après 10 000 échantillons et reste ensuite à moins de 1 % de
`(1200, 2,0)` — le pas fixe d'Adam laisse la petite oscillation habituelle,
qu'un schedule supprime.

### 11.3 Une perte spectrale, un pas par trame

C'est le motif qui rapproche le plus Faust de la façon dont les articles DDSP
entraînent : une perte sur un *spectre*, mise à jour une fois par trame. La
trame de `N = 8` échantillons entre dans le bloc par huit entrées ; à
l'intérieur, la perte met la trame à l'échelle par `g`, prend une FFT (`an.fft`
d'`analyzers.lib`), somme les modules et compare la somme à une cible ;
`descend_1D` tourne sur cette perte, en temps de tir :

```faust
il = library("interleave.lib");
an = library("analyzers.lib");
si = library("signals.lib");
no = library("noises.lib");
op = library("optimizers.lib");
N = 8;
target_energy = 4.0;
cmag(re, im) = sqrt(re * re + im * im + 0.000000001);
magsum = par(m, N, cmag) :> _;
// Le bloc reçoit les N échantillons de la trame comme arguments nommés (un
// opérateur de trame à entrées `_` libres verrait ses entrées dupliquées à chaque usage).
learn(x0, x1, x2, x3, x4, x5, x6, x7) =
    op.descend_1D(loss, op.adam_g(0.02, 0.9, 0.999, 1e-8), 0.01, 10.0, 1.0, 0.0)
with {
    // perte spectrale de la trame mise à l'échelle par g : (somme |X_k| - cible)^2
    loss(g) = (x0, x1, x2, x3, x4, x5, x6, x7) : par(i, N, *(g) : (_, 0)) : an.fft(N) : magsum : -(target_energy) <: _ * _;
};
process = no.noise : il.serialize_in(N) : (il.frame_clock(N), si.bus(N)) : ondemand(learn);
```

Exécutez avec `-n 40000 --skip 20000 --quiet` : `g` vaut en moyenne `0,3405` sur
la seconde moitié, avec une gigue de trame à trame d'environ `±0,03` — le
spectre d'une trame aléatoire varie, donc la perte est bruitée. L'optimum des
moindres carrés pour ce bruit se calcule à la main : `0,340`. Un module avec un
epsilon sous la racine garde la dérivée définie sur un bin vide.

Le commentaire dans le code est une règle à retenir : un opérateur de trame
écrit avec des entrées `_` libres ne doit pas circuler comme expression
ouverte, parce que chaque usage duplique ses entrées — l'arité du bloc explose
en « sequential composition mismatch ». Donnez au corps des arguments nommés.

Une variante garde le paramètre hors du bloc et le passe en entrée explicite ;
le bloc sort alors le gradient maintenu, et la mise à jour
`g - lr * grad * horloge` est conditionnée par l'horloge à cadence audio. Elle
atteint le même `0,34`. Ce qui ne marche *pas*, c'est de lire un signal audio
extérieur dans le corps par son nom : une définition référencée dans un corps
est instanciée à nouveau dans le temps propre du corps (`ba.time` dans un bloc
compte les déclenchements, un oscillateur extérieur devient un nouvel
oscillateur qui avance d'un pas par déclenchement), si bien que le signal
extérieur n'est vu qu'à travers une entrée. Gardez la graine, la perte et la
mise à jour dans le même domaine, ou reliez-les par les entrées du bloc.

Trois dernières choses sur les domaines d'horloge. `ma.SR` n'est pas adapté
dans `ondemand` (sa cadence est inconnue statiquement) : calculez les valeurs
qui dépendent de la cadence à l'extérieur et passez-les en entrée. `rad` ne
traverse pas une frontière de domaine ; ses formes cadencées sont l'objet de
la section 11.4. Et la référence pour les primitives elles-mêmes,
`upsampling` et `downsampling` compris, est
[docs/ondemand-note-fr.md](../docs/ondemand-note-fr.md).

### 11.4 Le mode inverse cadencé

Les boucles à bus de la section 10 ont leur forme cadencée,
`descend_N_rad_clocked` : le balayage inverse tourne à cadence audio dans la
trame, ses `N` gradients sont moyennés par `frame_mean`, et le pas est fait
dans un bloc `ondemand`, une fois par trame. Le FIR à seize coefficients de
la section 4.1, un pas toutes les 64 trames :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
il = library("interleave.lib");
N = 16;
x = no.noise;
taps = x <: par(i, N, @(i));
fir(h) = (h, taps) : ro.interleave(N, 2) : par(i, N, *) :> _;
h_star(i) = sin(0.5 * i) * exp(-0.2 * i);
target = fir(par(i, N, h_star(i)));
fir_loss = fir(si.bus(N)) : sq_err with { sq_err(y) = op.mse(y, target); };
h = op.descend_N_rad_clocked(N, il.frame_clock(64), fir_loss, op.sgd_g(0.5), -2.0, 2.0, 0.0, 0.0);
process = target - fir(h);
```

Exécutez par fenêtres de 1 000 échantillons (`-n 1000 --quiet`, puis `-n
2000 --skip 1000 --quiet`, etc.) et à côté la version par échantillon de la
section 4.1 (`descend_N_rad`, `lr = 0,02`) :
le résidu du cadencé vaut rms `0,21`, `6e-4`, `1,6e-6`, `3e-9` sur les quatre
premières fenêtres, celui du par-échantillon `0,10`, `2e-7`, puis `0`. Le
cadencé fait 64 fois moins de pas avec une vitesse 25 fois plus grande, et
chaque pas voit le gradient moyen de la trame : après 1 000 échantillons il a
fait 15 pas et le résidu est à `6e-4`, là où le par-échantillon en a fait
1 000 et est à `2e-7`. Il converge un peu plus lentement, pour un moteur qui
ne tourne qu'une fois par trame, ce qui compte quand le moteur est un Adam à
`N` états ou quand la mise à jour doit être rare par construction. Le prix
est celui de la section 11.1 : la constante de temps se compte en trames.

Un `rad` peut aussi vivre entièrement *dans* un bloc, perte et graines
comprises, et tourner alors à la cadence des trames sur une perte de trame,
comme la perte spectrale de la section 11.3 ; c'est ce que fait l'exemple 11
de [ddsp-examples-fr.md](ddsp-examples-fr.md), seize amplitudes harmoniques
ajustées par une perte spectrale par trame de 256 échantillons, les seize
gradients d'un balayage par trame. Ce qui reste interdit est un `rad` qui
traverserait la frontière du bloc, une perte dedans et une graine dehors.

## 12. Quand le départ est faux

Jusqu'ici tout partait assez près de la réponse. Cette section traite du
cas contraire : la perte a plusieurs bassins, ou un plateau, ou le paramètre
n'a pas de dérivée du tout. Les outils sont ceux de la section 9 de
l'overview ; chaque programme ci-dessous s'exécute comme les autres, et ses
chiffres sont vérifiés par la suite de tests.

### 12.1 Le paysage avant l'optimiseur

Une perte à deux puits, `(p² - 1)² + 0,3 p` : un puits peu profond en
`p = 0,96` (perte 0,29) et un puits profond en `p = -1,04` (perte -0,31),
séparés par une barrière en `p = 0,04`. La descente de gradient finit dans
le puits où elle commence :

```faust
op = library("optimizers.lib");
loss(p) = (p * p - 1.0) * (p * p - 1.0) + 0.3 * p;
process = op.descend_1D(loss, op.sgd_g(0.01), -3, 3, 1.0, 0), op.descend_1D(loss, op.sgd_g(0.01), -3, 3, -1.0, 0);
```

Exécutez avec `-n 4000 --every 1000` : depuis `p = 1` la première boucle se
pose à `0,960150`, depuis `p = -1` la seconde à `-1,035579`, et aucune ne
franchira jamais la barrière. Le point de départ décide de ce qu'on trouve ;
la suite de cette section consiste à le choisir, ou à le déplacer.

### 12.2 Partir d'une estimation

L'outil le plus fort est une estimation extérieure. La corde à guide d'onde
des `ddsp-examples` a un puits de ±1 Hz autour de sa hauteur, capturé par le
haut seulement ; plutôt que de deviner un départ, on observe la cible
pendant `T` échantillons, on fige une estimation de sa hauteur (ici le pic
d'autocorrélation de la cible sur une grille de retards de 161 à 279 Hz,
raccourci de 2 % pour tomber du côté d'où le puits capture) avec
`init_latch`, on tient la boucle à cet `init` mobile avec `init_reset`, et
on la relâche à `T` :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = 0.1 * no.noise;
string(d, g, s) = (+(s) : de.fdelay4(512, d - 1.0) : *(g) : si.smooth(0.3)) ~ _;
target = string(ma.SR / 220.0, 0.95, x);
mdl(d, s) = string(d, 0.95, s);
acf(k) = op.ema(0.999, target * (target @ (158 + 4 * k)));
lanes = par(k, 30, (acf(k), float(158 + 4 * k)));
pick(bv, bl, v, l) = select2(v > bv, bv, v), select2(v > bv, bl, l);
best_lag = lanes : seq(i, 29, (pick, si.bus(2 * (28 - i)))) : !, _;
T = 8192.0;
init = op.init_latch(T, best_lag * 0.98);
d = op.lsq_1D(mdl, op.nlms(0.02, 1e-6, 0.99), 100, 400, init, op.init_reset(T), target, x);
process = ma.SR / d, ma.SR / init;
```

Exécutez avec `-n 60000 --every 12000` : la voie de l'init tient
`222,772277 Hz` à partir de l'échantillon 8 192 ; la hauteur lit `223,30` à
12 000, `219,998` à 24 000 et `220,000007` à 48 000, sans qu'aucun départ
soit choisi à la main. Les trente retards coûtent trente produits lissés,
pas trente modèles.

### 12.3 Quitter un puits peu profond par le bruit

`langevin_g` est le pas SGD plus un bruit d'écart-type `sqrt(2 lr temp)` :
à température fixe le paramètre échantillonne `exp(-perte / temp)` au lieu
de se poser, et avec la température recuite vers zéro il explore tant qu'il
fait chaud et descend une fois refroidi. Sur les deux puits, depuis le puits
peu profond :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
loss(p) = (p * p - 1.0) * (p * p - 1.0) + 0.3 * p;
noise = no.noise * sqrt(3.0);
temp = op.ramp_exp(0.5, 0.0, 20000.0);
p_sgd = op.descend_1D(loss, op.sgd_g(0.01), -3, 3, 1.0, 0);
p_langevin = op.descend_1D(loss, op.langevin_g(0.01, temp, noise), -3, 3, 1.0, 0);
p_cold = op.descend_1D(loss, op.langevin_g(0.01, 0.0, noise), -3, 3, 1.0, 0);
process = p_sgd, p_langevin, p_cold;
```

Exécutez avec `-n 200000 --every 40000` : SGD reste à `0,960150` ;
Langevin, avec `temp` de 0,5 à 0 sur une constante de temps de 20 000
échantillons, passe la barrière tant qu'il fait chaud (`-0,899` à 40 000,
encore agité) et refroidit dans le puits profond, `-1,03557` en moyenne sur
les 20 000 derniers échantillons ; la troisième voie, Langevin à
température 0, est SGD bit pour bit. Le bruit quitte un puits peu profond ;
il n'attire pas sur un plateau plat, et il ne choisit pas le puits le plus
profond avec certitude.

### 12.4 Plusieurs départs

Sans estimation, on part de plusieurs endroits. `multistart_1D` fait
tourner `K` descentes en parallèle et suit celle dont la perte lissée est la
plus basse ; `grid_then_descend_1D` note `K` candidats fixes pendant `T`
échantillons sans aucune tangente, puis lance une descente depuis le
meilleur ; `grid_init(K, lo, hi)` répartit les départs sur les bornes :

```faust
op = library("optimizers.lib");
loss(p) = (p * p - 1.0) * (p * p - 1.0) + 0.3 * p;
process = op.multistart_1D(4, op.grid_init(4, -3.0, 3.0), loss, op.sgd_g(0.01), -3, 3, 0.999, 0),
          op.grid_then_descend_1D(8, 2000, op.grid_init(8, -3.0, 3.0), loss, op.sgd_g(0.01), -3, 3, 0);
```

Exécutez avec `-n 12000 --every 2000` : des quatre descentes depuis -2,25,
-0,75, 0,75 et 2,25, les deux de gauche finissent dans le puits profond et
la boucle suit l'une d'elles, `-1,035579` avec l'index `1` (leurs pertes
sont égales à l'arrondi près, l'index peut lire 0 ou 1) ; la grille note ses
huit cellules pendant 2 000 échantillons, retient celle en -1,125 (index
`2`, la sortie tenue lit `-1,116`, la cellule moins un pas), et la descente
qui en part se pose à `-1,035579` dès 4 000.

La même chose sur la corde, en forme moindres carrés avec quatre départs,
dont un seul dans la zone de capture :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = 0.1 * no.noise;
string(d, g, s) = (+(s) : de.fdelay4(512, d - 1.0) : *(g) : si.smooth(0.3)) ~ _;
target = string(ma.SR / 220.0, 0.95, x);
mdl(d, s) = string(d, 0.95, s);
init(k) = ma.SR / ba.take(k + 1, (176.0, 200.0, 228.0, 264.0));
learned = op.multistart_lsq_1D(4, init, mdl, op.nlms(0.02, 1e-6, 0.99), 100, 400, 0.999, 0, target, x);
process = ma.SR / (learned : _, !), (learned : !, _);
```

Exécutez avec `-n 80000 --every 16000` : l'index vaut `2`, le départ à
228 Hz, dès 16 000 échantillons, et la hauteur `219,995` à 16 000,
`220,000005` à 48 000. Quatre cordes et leurs tangentes compilent en
quelque 60 ms. Une grille n'aurait pas trouvé ce puits : large de ±1 Hz sur
une plage de 110 à 441 Hz, il lui faudrait des centaines de cellules.

### 12.5 Redémarrer quand rien ne progresse

Au prix d'un seul modèle, `descend_1D_restart` parcourt une suite de
départs : quand la perte lissée est au-dessus de `eps_l` et n'a pas baissé
de `rel` sur les `W` derniers échantillons (vérifié à partir de `2 W` après
un départ, le paramètre tenu pendant les `W` premiers le temps que le modèle
se pose), la déviation est remise à zéro et le départ suivant est pris. Sur
les deux puits, depuis le puits peu profond :

```faust
op = library("optimizers.lib");
loss(p) = (p * p - 1.0) * (p * p - 1.0) + 0.3 * p;
init(k) = select2(k, 1.0, -1.0);
process = op.descend_1D_restart(2, init, loss, op.sgd_g(0.01), -3, 3, 4000, 0.05, 0.1, 0);
```

Exécutez avec `-n 30000 --every 3000` : index `0` et `p = 1` tenu jusqu'à
4 000, puis `0,960150` dans le puits peu profond ; à 8 000 la perte (0,29,
au-dessus de `eps_l = 0,1`) n'a pas bougé depuis 4 000 échantillons, la
boucle prend le second départ, `p = -1`, index `1`, et se pose à
`-1,035579` dès 15 000, où la perte est sous `eps_l` et où plus aucun
redémarrage ne se déclenche. Le test porte sur le progrès, non sur un
gradient petit : sur la corde, le gradient est *plus grand* sur le plateau
que dans le puits. Et un départ pris après une dérive n'est pas une boucle
neuve : sur la corde, le modèle, sa tangente et le moteur gardent l'état de
la dérive, et un redémarrage depuis 228 Hz ne verrouille pas comme une
boucle neuve partie de 228 Hz ; la perte à deux puits n'a pas cette mémoire.

### 12.6 Apprendre sans gradient

Certains paramètres n'ont pas de dérivée : une longueur de retard entière,
un `select2`, une position dans une table. `fad` leur donne une tangente nulle et
aucune boucle des sections précédentes ne peut les déplacer.
`spsa_1D_clocked` évalue la perte en `p + c` et `p - c` sur chaque trame
(la même excitation pour les deux) et donne `(L+ - L-) / 2c` à un moteur
ordinaire, une fois par trame. Un peigne `x + x @ 200` sur un bruit filtré,
son retard entier :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise : fi.lowpass(1, 200.0);
target = x + (x @ 200);
mdl(d) = x + de.delay(512, int(d), x);
loss(d) = op.mse(mdl(d), target);
clock = ((+(1) : %(256)) ~ _) == 0;
d = op.spsa_1D_clocked(clock, loss, op.adam_g(0.5, 0.9, 0.999, 1e-8), 2.0, 0, 500, 160, 0);
process = int(d), (fad(mdl(d), d) : !, _);
```

Exécutez avec `-n 60000 --every 10000` : la seconde voie, la tangente `fad`
du modèle par rapport à `d`, vaut identiquement `0` ; la première, `int(d)`,
fait 160, 170, 187, 199, et lit `200` à partir de 40 000 : le retard caché,
trouvé par deux évaluations par trame. `search_1D_clocked`, la stratégie
d'évolution (1+1), se passe de moteur : un candidat `p + sigma u` par trame,
gardé quand sa perte est plus basse. Sur un choix discret :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = no.noise;
mdl(p) = select2(p > 0.5, 0.2 * x, 0.7 * x);
loss(p) = op.mse(mdl(p), 0.7 * x);
clock = ((+(1) : %(64)) ~ _) == 0;
process = op.search_1D_clocked(clock, loss, 1.0, -2, 2, 0, 0), op.descend_1D(loss, op.sgd_g(0.5), -2, 2, 0, 0);
```

Exécutez avec `-n 6000 --every 1000` : la recherche lit `0,825585` dès
1 000, sur la branche qui correspond (la perte y est 0) ; `descend_1D` lit
`0` tout du long, la tangente à travers la comparaison étant nulle.

### 12.7 Élargir le bassin par la perte

Le dernier outil change le paysage lui-même. `bank_log_energy_loss` compare
des énergies lissées en log par bande d'un banc passe-bande, la forme par
banc de filtres de la perte spectrale multi-résolution : elle ignore la
phase, si bien que sur la corde le puits de ±1 Hz de la forme d'onde devient
une pente vers 220 Hz d'environ 218 à 226 Hz (le balayage de
`tests/corpus/opt_landscape_string.dsp`, section 5 de l'overview).
L'apprentissage à travers elle depuis 224 Hz, à côté de l'erreur de forme
d'onde :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
x = 0.1 * no.noise;
string(d, g, s) = (+(s) : de.fdelay4(512, d - 1.0) : *(g) : si.smooth(0.3)) ~ _;
target = string(ma.SR / 220.0, 0.95, x);
mdl(d, s) = string(d, 0.95, s);
bank(d) = op.bank_log_energy_loss(8, 150.0, 4800.0, 0.999, 1e-9, mdl(d, x), target);
d_bank = op.descend_1D(bank, op.sgd_g(0.0001), 100, 400, ma.SR / 224.0, 0);
d_wave = op.lsq_1D(mdl, op.nlms(0.02, 1e-6, 0.99), 100, 400, ma.SR / 224.0, 0, target, x);
process = ma.SR / d_bank, ma.SR / d_wave;
```

Exécutez avec `-n 300000 --every 50000` : par la perte du banc la hauteur
lit `223,25` à 50 000, `220,04` à 100 000 et `220,000000` en moyenne sur les
20 000 derniers échantillons ; la vitesse est 1e-4, sous le `1 - a = 1e-3`
du lissage de la perte, comme en section 7.2 (5e-4 oscille). La moitié
honnête : l'erreur de forme d'onde atteint aussi `220,000000` depuis
224 Hz, portée par la pente de son plateau, et depuis 200 ou 214 Hz les deux
échouent, le paysage du banc ayant des extrema locaux là où les harmoniques
des deux cordes s'alignent. L'élargissement est réel ; sur cette corde il
n'achète aucun départ que l'erreur de forme d'onde ne sache pas traiter.
`corr_loss` retire la pente du plateau mais n'est pas plus large, et
`frame_spectral_loss` est la forme par trame pour un corps `ondemand`, comme
en section 11.3.

## 13. Les curseurs d'un programme existant

Tous les programmes jusqu'ici étaient écrits pour apprendre. Cette dernière
section en prend un écrit pour un musicien : elle lit les curseurs du
programme et mesure l'effet de chacun, avec `fad` et `rad` seuls (13.1),
puis les apprend avec la boucle cadencée de la section 11.2, sans réécrire
le programme (13.2).

### 13.1 Lire et mesurer les curseurs d'un programme

Jusqu'ici chaque paramètre était un argument de fonction, écrit pour que
`fad` puisse le prendre comme graine. Un vrai programme a plutôt des
curseurs : des `hslider` dans leurs propres unités, et personne ne veut le
réécrire en fonction de ses boutons. Deux primitives les lisent, sans
réécrire le programme :

- `cinputs(e)` liste les entrées de contrôle de `e` dans l'ordre de son
  interface ;
- `cinput(i, e)` donne la `i`-ième sous la forme `(widget, défaut, min, max,
  pas)`.

Prenons un programme de deux lignes, écrites comme on écrit un effet :

```faust
e = fi.lowpass(1, hslider("cutoff", 1000, 50, 5000, 1)) : *(hslider("gain", 0.5, 0, 2, 0.01));
```

D'abord, ce qu'il expose :

```faust
import("stdfaust.lib");
e = fi.lowpass(1, hslider("cutoff", 1000, 50, 5000, 1)) : *(hslider("gain", 0.5, 0, 2, 0.01));
N = outputs(cinputs(e));
process = N, par(i, N, cinput(i, e) : !, si.bus(4));
```

Exécutez avec `-n 1` : `2, 1000, 50, 5000, 1, 0.5, 0, 2, 0.01`. C'est le
nombre de contrôles, puis la valeur par défaut, le minimum, le maximum et le
pas de `cutoff` et de `gain`, dans l'ordre de l'interface. Ce sont des
constantes de compilation.

Avant d'apprendre les curseurs d'un programme, il vaut la peine de demander
desquels la sortie dépend vraiment au réglage courant. `controls.lib` répond
en deux lignes. `ct.gradient_fad(e)` est `fad(e, cinputs(e))` : les sorties
de `e`, puis la dérivée de chaque sortie par rapport à chaque curseur, dans
l'ordre de `cinputs`. `ct.gradient_rad(e)` est `rad(e, cinputs(e))` : la même
question par un seul balayage inverse, quel que soit le nombre de curseurs,
pour la somme des sorties.

Le programme étudié est un effet à sept curseurs : un passe-haut serré, un
drive vers `tanh`, un passe-bas de tonalité, un trémolo (`depth`, `rate`), et
deux gains de sortie en série, `level` et `trim`. Chaque dérivée est
multipliée par la plage de son curseur (`ct.range`), si bien que toutes les
colonnes se lisent de la même façon : de combien la sortie bougerait, au
premier ordre, si ce curseur parcourait toute sa plage.

```faust
import("stdfaust.lib");
ct = library("controls.lib");
e = fi.highpass(1, hslider("tight", 80, 20, 400, 1))
  : *(ba.db2linear(hslider("drive", 12, 0, 30, 0.1))) : ma.tanh
  : fi.lowpass(1, hslider("tone", 3000, 500, 8000, 1))
  : *(1 - hslider("depth", 0, 0, 1, 0.01) * (0.5 + 0.5 * sin(2 * ma.PI * os.phasor(1, hslider("rate", 4, 0.5, 10, 0.01)))))
  : *(ba.db2linear(hslider("level", -6, -40, 0, 0.1)))
  : *(ba.db2linear(hslider("trim", 0, -12, 12, 0.1)));
x = 0.3 * (0.7 * os.sawtooth(110) + 0.3 * no.noise);
process = x : ct.gradient_fad(e) : _, par(i, ct.count(e), *(ct.range(i, e)));
```

Exécutez avec `-n 44100 --quiet` et lisez le `rms` de chaque colonne. La
première est la sortie, `0,174`. Puis, dans l'ordre de `cinputs` (depth,
drive, level, rate, tight, tone, trim) : `0,107`, `0,443`, `0,804`, `0`,
`0,397`, `0,0855`, `0,482`. Trois lectures :

- **`rate` vaut exactement zéro.** À `depth = 0` le trémolo est coupé, et sa
  vitesse ne change rien. Une descente ne le déplacerait jamais : une
  direction plate, pas un petit gradient.
- **`level` et `trim` sont un seul gain.** Leurs colonnes sont dans le
  rapport de leurs plages, `0,804 / 0,482 = 40 / 24` : par décibel, les deux
  dérivées sont le même signal. Aucune perte ne peut les distinguer, et les
  apprendre tous deux ne déplace que leur somme.
- **`tone` déplace peu la sortie à ce réglage** : `0,0855` pour toute sa
  plage de 7500 Hz, un dixième de la colonne de `level`. Sa dérivée n'est
  pas nulle, mais une descente sur elle serait lente et bruitée.

La carte dépend du réglage. Avec le trémolo en marche, `rate` s'éveille :

```faust
import("stdfaust.lib");
ct = library("controls.lib");
e = fi.highpass(1, hslider("tight", 80, 20, 400, 1))
  : *(ba.db2linear(hslider("drive", 12, 0, 30, 0.1))) : ma.tanh
  : fi.lowpass(1, hslider("tone", 3000, 500, 8000, 1))
  : *(1 - hslider("depth", 0, 0, 1, 0.01) * (0.5 + 0.5 * sin(2 * ma.PI * os.phasor(1, hslider("rate", 4, 0.5, 10, 0.01)))))
  : *(ba.db2linear(hslider("level", -6, -40, 0, 0.1)))
  : *(ba.db2linear(hslider("trim", 0, -12, 12, 0.1)));
x = 0.3 * (0.7 * os.sawtooth(110) + 0.3 * no.noise);
on = ["depth": 0.5 -> e];
process = x : ct.gradient_fad(on) : _, par(i, ct.count(on), *(ct.range(i, on)));
```

La modulation littérale `["depth": 0.5 -> e]` fixe la profondeur à 0,5 ; ce
n'est plus un contrôle, et les six colonnes sont drive, level, rate, tight,
tone, trim. Avec la même exécution, `rate` lit `1,06`, et le `peak` de sa
colonne croît avec la fenêtre : `2,93` sur une demi-seconde, `6,02` sur
une, `12,1` sur deux. La phase du trémolo s'accumule, si bien que sa
dérivée par rapport à la vitesse croît linéairement avec le temps. Une
sensibilité est un énoncé local, et celle-ci l'est aussi dans le temps :
une vitesse s'apprend sur une fenêtre courte, ou par une perte qui ne
dépend pas de la phase.

`ct.gradient_rad` répond à une autre question. Il dérive la **somme** des
sorties : c'est l'outil pour une seule grandeur scalaire de la sortie par
rapport à tous les curseurs, en un balayage. Ici, l'énergie de la sortie,
`y²`, comparée à la même dérivée prise par `fad` :

```faust
import("stdfaust.lib");
ct = library("controls.lib");
e = fi.highpass(1, hslider("tight", 80, 20, 400, 1))
  : *(ba.db2linear(hslider("drive", 12, 0, 30, 0.1))) : ma.tanh
  : fi.lowpass(1, hslider("tone", 3000, 500, 8000, 1))
  : *(1 - hslider("depth", 0, 0, 1, 0.01) * (0.5 + 0.5 * sin(2 * ma.PI * os.phasor(1, hslider("rate", 4, 0.5, 10, 0.01)))))
  : *(ba.db2linear(hslider("level", -6, -40, 0, 0.1)))
  : *(ba.db2linear(hslider("trim", 0, -12, 12, 0.1)));
x = 0.3 * (0.7 * os.sawtooth(110) + 0.3 * no.noise);
energy = e : \(y).(y * y);
process = x <: ct.gradient_rad(energy), (ct.gradient_fad(energy) : !, si.bus(ct.count(e)));
```

Les colonnes sont l'énergie, ses sept voies `rad`, puis ses sept voies
`fad`. Comme en section 10.5, une voie `rad` est une contribution par
échantillon au gradient du bloc, qui a un sens sommée sur le bloc. Exécutez
avec `--block 4096 -n 8192 --out energy.npy` et sommez chaque voie sur
chaque bloc de 4096 échantillons :

- **premier bloc**, depuis un état remis à zéro : les deux jeux de sommes
  concordent à `1e-14`. L'énergie baisse avec `depth` (`-219,7`), monte avec
  `drive` (`20,95`), ne dépend pas de `rate` (`0`), et `level` comme `trim`
  donnent `29,18`, soit l'énergie du bloc (`126,7`) fois
  `ln(10)/10 = 0,230259` à tous les chiffres affichés : un décibel d'énergie
  par décibel de gain, exactement ;
- **second bloc** : `drive` lit `20,196` par `rad` et `20,206` par `fad`, et
  `tight` `-0,7925` contre `-0,7899`. Le balayage inverse tient l'état au
  début du bloc (BPTT tronquée, section 10.5) ; `fad` porte tout
  l'historique. Les gains et le trémolo, qui n'ont pas d'état, concordent
  toujours.

`gradient_fad` donne donc une sensibilité par échantillon de chaque sortie à
chaque curseur, la carte ci-dessus ; `gradient_rad` donne le gradient d'un
scalaire sommé sur un bloc, pour le coût d'un balayage, ce qui est le choix
quand les curseurs sont nombreux et que la question est un seul nombre. Ni
l'un ni l'autre n'est une perte : pour apprendre les curseurs, dérivez une
perte de la sortie, ce que font `adaptive_fad` et `adaptive_rad`
(section 13.2, la suivante).

### 13.2 Apprendre les curseurs sans réécrire le programme

La section 13.1 a lu les curseurs et mesuré leur effet ; les apprendre
demande une troisième primitive. La modulation joker
`["*": (!, _) -> e]` remplace chaque curseur de `e` par une entrée
supplémentaire, dans le même ordre. Le modulateur `(!, _)` jette le
curseur et transmet la nouvelle entrée.

`op.adaptive_fad(e, perte, upd, horloge, reset, x, t)` assemble les trois
primitives avec la boucle cadencée de la section 11.2. Elle compte les contrôles, part
de la valeur par défaut de chacun, les rebranche, et à chaque tir de
l'horloge fait un pas sur la moyenne par trame de leurs gradients `fad`,
chaque paramètre borné par la plage de son curseur. Ses sorties sont celles
de `e` sur les paramètres appris, suivies des paramètres dans l'ordre de
l'interface. Les curseurs rebranchés quittent l'interface.

Le programme à apprendre est la chaîne à deux curseurs de la section 13.1,
et la cible est la même chaîne à 2500 Hz et avec un gain de 1,2. D'abord
l'appel à `adaptive_fad` tel que le donne la documentation de la
bibliothèque, avec une seule vitesse d'Adam pour les deux curseurs :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
il = library("interleave.lib");
e = fi.lowpass(1, hslider("cutoff", 1000, 50, 5000, 1)) : *(hslider("gain", 0.5, 0, 2, 0.01));
x = 0.3 * no.noise;
target = x : fi.lowpass(1, 2500) : *(1.2);
upd = op.adam_g(0.01, 0.9, 0.999, 1e-8);
process = op.adaptive_fad(e, op.mse, upd, il.frame_clock(256), 0, x, target) : \(y, cutoff, gain).(cutoff, gain, y - target);
```

Exécutez avec `-n 80000 --every 10000`. La coupure lit `1000,40` à 10 000
échantillons, `1002,00` à 50 000 et `1002,73` à 70 000 : Adam la déplace
d'environ sa vitesse, 0,01 Hz par pas. Le gain ne s'arrête pas à 1,2. Il lit
`0,875`, `1,585` et `1,631`, et compense par le niveau les aigus qui
manquent. Le résidu vaut encore `0,035` rms sur les 10 000 derniers
échantillons. C'est de nouveau la section 5.1, sur un vrai programme : une
seule vitesse pour deux unités, et un mauvais compromis que la perte accepte.

Le remède est aussi celui de la section 5 : donner à chaque curseur une
vitesse dans ses propres unités. `cinput` donne la plage, si bien qu'un pas
de 1 % de celle-ci s'écrit une fois pour tout programme :

```faust
import("stdfaust.lib");
op = library("optimizers.lib");
il = library("interleave.lib");
e = fi.lowpass(1, hslider("cutoff", 1000, 50, 5000, 1)) : *(hslider("gain", 0.5, 0, 2, 0.01));
x = 0.3 * no.noise;
target = x : fi.lowpass(1, 2500) : *(1.2);
N = outputs(cinputs(e));
range(i) = cinput(i, e) : !, !, \(lo, hi).(hi - lo), !;
upd = par(i, N, op.adam_g(0.01 * range(i), 0.9, 0.999, 1e-8));
process = op.adaptive_fad(e, op.mse, upd, il.frame_clock(256), 0, x, target) : \(y, cutoff, gain).(cutoff, gain, y - target);
```

Même exécution. La coupure lit `2574,73` à 10 000, `2500,47` à 40 000 et
`2499,98` à 60 000, et le gain `1,1752`, `1,1998` et `1,200001`. Sur les
10 000 derniers échantillons ils valent `2500,0005` et `1,1999997`, et le
résidu `2,4e-8` rms. La valeur à 10 000 est au milieu de la descente, le
genre de valeur qui bouge en premier quand les bibliothèques changent
(section 0.1) ; les trois dernières sont son point d'arrivée. `upd` est une liste de `N` moteurs, un par contrôle dans
l'ordre de `cinputs`. Ce peut aussi être un seul moteur, comme plus haut, ou
des moteurs de natures différentes. `controls.lib` regroupe ce motif :
`ct.by_range(f, k, e)` applique `f` à `k` fois la plage de chaque contrôle,
si bien que la liste ci-dessus s'écrit
`ct.by_range(\(lr).(op.adam_g(lr, 0.9, 0.999, 1e-8)), 0.01, e)`.

Trois remarques :

- `reset`, ici 0, renvoie chaque paramètre à sa valeur par défaut quand il
  est non nul ; `button("reset")` donne ce bouton à l'hôte.
- Quand c'est l'hôte qui doit faire les pas (`faustprobe --train`, section
  10.4), `fad(perte, cinputs(e))` ou `rad(perte, cinputs(e))` donne
  directement le gradient par rapport à chaque curseur de `e`.
- Ce que l'opérateur supprime, c'est la réécriture, pas la modélisation. Les
  coordonnées, les vitesses et ce que la sortie permet d'identifier restent
  ceux du modèle. Deux gains en série restent un seul gain (les colonnes
  `level` et `trim` de la section 13.1), un curseur dont la colonne est
  nulle au départ (`rate` à `depth = 0`) ne bouge pas, et une fonction non
  dérivable à la valeur par défaut d'un curseur (par exemple `abs` en 0) y
  arrête toujours la descente. Mesurer d'abord la carte dit à quoi
  s'attendre.

`adaptive_rad` a la même forme, avec un balayage inverse au lieu de `N`
tangentes, ce qui vaut la peine au-delà de quelques dizaines de contrôles. À
travers une récursion, toutefois, il ne voit que le terme direct (section
10.5) : sur un filtre, prenez `adaptive_fad`. L'exemple 15 de
[ddsp-examples-fr.md](ddsp-examples-fr.md) apprend ainsi les six curseurs
d'une pédale de saturation ; son `mid_gain` part de −3 dB plutôt que de 0,
où le module du pic ne dépend pas de `mid_freq` (section 13.1) : parti
de là, la descente se pose dans un autre bassin, le cas de la section 12.

## 14. Pour aller plus loin

- **Effets adaptatifs.** La section 6 de
  [docs/fad-rad-synthesis-fr.md](../docs/fad-rad-synthesis-fr.md) est une
  boucle de contrôle actif du bruit (FxLMS) écrite avec `fad` ; le fichier du
  corpus `tests/corpus/auto_wah_fad_host.dsp` est un auto-wah dont les
  gradients sont exposés à l'hôte.
- **Pertes spectrales.** `tests/corpus/ondemand_fad_spectral_loss_008.dsp`
  différencie une perte calculée sur une trame FFT, le pendant par trame de la
  section 7.2.
- **Exemples complets.** [ddsp-examples-fr.md](ddsp-examples-fr.md) : quinze
  programmes DDSP avec leurs tests — un notch adaptatif, un mode calibré par
  Gauss-Newton, un modèle d'ampli, un diode clipper appris à travers son
  solveur implicite, une réverbération FDN, une corde accordée à travers son
  retard fractionnaire (`fad`) ; un annuleur d'écho, un waveshaper neuronal,
  des gradients par bloc pour un hôte, un ampli GRU entraîné par BPTT par
  blocs, un synthétiseur harmonique ajusté par une perte spectrale dans un
  bloc `ondemand` (`rad`) ; une réverbération qui se calibre puis cesse de
  payer son apprentissage (`gated`, `on_change`) ; une pédale de saturation
  qui apprend ses six curseurs d'un enregistrement sans être réécrite
  (`adaptive_fad`).
- **Beaucoup de paramètres.** `tests/corpus/opt_descend_n_rad_fir16.dsp` et
  `tests/corpus/opt_lsq_n_rad_nlms_fir8.dsp` sont les boucles à bus sur des
  FIR ; `tests/corpus/opt_bus_fad_vs_rad_fir16.dsp` fait tourner côte à côte
  la version directe et la version inverse.
- **Mode inverse et hôtes.** [docs/rad-note-en.md](../docs/rad-note-en.md)
  pour l'algorithme, [docs/rad-usage-en.md](../docs/rad-usage-en.md) pour le
  flux de travail.
- **Quand le départ est faux.** La section 9 de
  [optimizers-overview-fr.md](optimizers-overview-fr.md) sur ce que la
  descente de gradient demande au paysage, et la section 12 ci-dessus pour
  les outils, un programme chacun.
- **La bibliothèque elle-même.** Chaque fonction d'[optimizers.lib](optimizers.lib)
  porte un exemple `#### Test` compilé par la suite de tests ; ce sont les
  plus petits usages fonctionnels de chaque fonction.

## 15. Murs fréquents

| Symptôme | Cause probable | Remède |
|---|---|---|
| Le paramètre ne bouge jamais | sa dérivée est nulle : il traverse un bouton, une case à cocher, une conversion ou une comparaison entière dans le modèle, ou une borne de la bibliothèque (`min`, `max`) qu'il a atteinte (0.1) | garder le chemin du paramètre en arithmétique flottante, et dans les bornes |
| Les valeurs de cette page diffèrent dans leurs derniers chiffres | les bibliothèques ont changé depuis l'écriture de la page : une réalisation, un signal de test, une borne (0.1) | comparer d'abord où l'exécution converge ; bissecter les commits des bibliothèques si le point d'arrivée a bougé |
| Il bouge dans le mauvais sens | convention de signe : avec `r = modèle - cible` le gradient MSE est `+2 r j` ; la note de synthèse utilise `err = cible - modèle` et `-err * j` | choisir une convention |
| `NaN` au bout d'un moment | `abs` (dérivée `x/\|x\|`) ou un filtre devenu instable | pertes lisses (`logcosh`, `pseudo_huber`), coefficients de réflexion pour les pôles |
| Un paramètre converge, un autre rampe | unités différentes sous une seule vitesse | domaine log, Adam/Lion, ou `lm_2D` |
| La boucle oscille avec une perte énergétique | l'optimiseur est plus rapide que le lissage de la perte | baisser `lr` sous `1 - a` |
| Gigue à la fin | pas fixe sur un gradient bruité | `lr_exp`/`lr_cos`, `polyak`, ou SGD au lieu d'Adam |
| `(a, b) = f(...)` ne parse pas | Faust n'a pas de destructuration | `a = f(...) : _, !; b = f(...) : !, _;` |
| `mdl(opts)` a la mauvaise arité | une expression multi-sorties est un seul argument | projeter chaque sortie et les passer séparément |
| Converge en double mais pas en simple précision | perte de précision dans les tangentes récursives | compiler avec `-double` |
| `sequential composition mismatch` autour d'un bloc `ondemand` | un opérateur de trame à entrées `_` libres utilisé plusieurs fois | donner au corps des arguments nommés, un par échantillon de la trame |
| Un bloc ignore ce qui se passe dehors | une définition référencée dans le corps est instanciée à nouveau dans le temps du corps, ce n'est pas le signal extérieur | passer les signaux extérieurs en entrées explicites du bloc |
| Une boucle à bus n'apprend rien, les coefficients errent autour de zéro | `op.mse(_, t)` (toute fonction appliquée à un `_` libre) est un bloc à deux entrées : `:>` répartit les coefficients entre elles | nommer l'entrée de la perte : `\(y).(op.mse(y, t))` |
| Une boucle `_rad` converge moins vite que la boucle `fad` sur un modèle récursif | dans une boucle, `rad` renvoie le terme direct, l'état passé tenu fixe | les boucles `fad` pour les modèles récursifs, les unes ou les autres pour les modèles sans récursion |
| Il dérive au lieu de converger, la perte restant haute | le mauvais bassin : un puits trop étroit pour le départ, ou un plateau en pente | une estimation comme `init` (12.2), plusieurs départs (12.4), un redémarrage sur absence de progrès (12.5), une perte qui élargit le puits (12.7) |
| Il ne bouge jamais alors que la perte est haute | le paramètre n'a pas de dérivée : un retard entier, un `select2`, une position dans une table | `spsa_1D_clocked` ou `search_1D_clocked` (12.6) |
| `multistart` hésite entre deux boucles | leurs pertes lissées sont égales à l'arrondi près, le même puits atteint deux fois | lire le paramètre, pas l'index ; ou moins de départs |
| Un curseur appris saute à sa borne au premier pas et y reste | le modèle passe par une fonction non dérivable à la valeur par défaut du curseur : `fi.peak_eq` prend `abs` de son gain, dont la dérivée en 0 dB n'est pas un nombre | un équivalent lisse (`fi.peak_eq_rm`) ou une autre valeur par défaut (13.2) |
| La pente `fad` d'un solveur implicite manque d'un terme | l'itération part de `vprev`, le signal même que l'équation tient fixe : `fad(G(vprev, v), v)` avec `v = vprev` dérive les deux | partir d'un prédicteur ou de tout signal distinct |

## Glossaire

- **Modèle** : l'expression Faust dont les paramètres sont appris.
- **Cible** : le signal que le modèle devrait produire.
- **Perte** : une mesure scalaire de l'erreur à l'échantillon courant.
- **Gradient** : la dérivée de la perte par rapport aux paramètres ;
  **sensibilité** (`j`) : la dérivée de la sortie du modèle.
- **Graine** : le signal par rapport auquel `fad` ou `rad` dérive. Une graine
  est une inconnue à part entière : la façon dont elle est calculée est
  oubliée, si bien qu'une graine calculée à partir d'une autre ne laisse rien
  passer (section 2).
- **Tangente** : une dérivée produite par l'AD en mode direct (`fad`).
- **Terme direct** : la dérivée de la sortie d'un modèle récursif par rapport
  à un paramètre, son état passé tenu fixe ; ce que `rad` renvoie dans une
  boucle, et le gradient de la régression pseudo-linéaire du filtrage
  adaptatif.
- **Moteur** : la fonction qui transforme un gradient (ou un résidu et une
  sensibilité) en pas.
- **Vitesse d'apprentissage** (`lr`) : la taille du pas ; un **schedule** la
  fait varier.
- **Résidu** (`r`) : `modèle - cible`.
- **Reparamétrisation** : apprendre un paramètre transformé (un log, un
  coefficient de réflexion) pour que toute valeur soit admissible.
