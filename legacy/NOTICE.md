# Provenance et licence

## Licence

**AGPL-3.0** (voir `LICENSE`). Ce choix a été fait pour pouvoir réutiliser la crypto
d'enregistrement de la référence `chiaki-ng`, elle-même AGPL-3.0, sans zone grise.
Conséquence : toute distribution de `reflet`, y compris comme service réseau, doit
fournir les sources correspondantes.

## Code tiers et portages

`third_party/chiaki_rpcrypt/rpcrypt.c` est copié de `chiaki-ng` v1.10.1
(commit `43728af`), sous AGPL-3.0. Il conserve son en-tête SPDX d'origine. Les fichiers
`third_party/chiaki_compat/` (en-têtes de compatibilité et shim EVP) sont écrits pour ce
projet.

`src/rudp.cpp` est un portage C++ de `chiaki-ng` `lib/src/remote/rudp.c` (même
version/commit), sous AGPL-3.0 ; l'attribution figure en tête du fichier. La logique
d'échange HTTP sur RUDP de `src/regist.cpp` suit `lib/src/regist.c` et `lib/src/http.c`
(`chiaki_send_recv_http_header_psn`), même licence.

`src/psn_holepunch.cpp` porte le punch de `chiaki-ng` `lib/src/remote/holepunch.c`
(`check_candidates`, `send_response_ps`) : paquets de 88 octets, confirmation XOR et
sélection de candidat. La séquence OFFER/RESULT/ACCEPT de `src/psn_apple.mm` suit le
même fichier. Attribution en tête de `src/psn_holepunch.cpp`, sous AGPL-3.0.

`src/psn_auth.cpp` reprend l'URL d'autorisation Remote Play et les scopes de
`chiaki-ng` (`gui/include/psnaccountid.h`, `gui/src/psntoken.cpp`), sous AGPL-3.0.

Dépendance externe : `libsecp256k1` (MIT), récupérée à la configuration par CMake
(`FetchContent`, tag `v0.6.0`). Aucun code n'en est copié dans ce dépôt.

## Ce qui a été observé, pas copié

Les faits de protocole (`docs/protocol-spec.md`), les mesures runtime
(`docs/findings.md`) et le modèle de débit viennent de l'analyse d'une application
tierce installée localement et d'une session capturée passivement sur le réseau de
l'auteur, sans contournement de protection ni injection.

## Marques

PlayStation, PS5, DualSense et Asobi sont des marques de leurs détenteurs respectifs.
Ce projet n'est ni affilié ni approuvé par Sony Interactive Entertainment ni par
Inside Internet.
