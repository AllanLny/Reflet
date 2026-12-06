# Références

## Référence principale (lecture seule, non vendorée)

- Dépôt : `https://github.com/chiaki-ng/chiaki-ng`
- Commit examiné : `43728af` (2026-11-03, v1.10.1)
- Clone local : `~/Applications/refs/chiaki-ng` (hors de ce dépôt)
- Licence : **AGPL-3.0**

Fichiers qui ont servi à établir `protocol-spec.md` :

| Sujet | Fichier |
| --- | --- |
| Schéma protobuf | `lib/protobuf/takion.proto` |
| Framing, poignée de main, paquets AV | `lib/src/takion.c`, `lib/include/chiaki/takion.h` |
| Crypto de session | `lib/src/gkcrypt.c`, `lib/include/chiaki/gkcrypt.h` |
| Crypto d'enregistrement | `lib/src/rpcrypt.c`, `lib/include/chiaki/rpcrypt.h` |
| Enregistrement HTTP | `lib/src/regist.c` |
| RUDP (Remote Play over Internet) | `lib/src/remote/rudp.c`, `lib/include/chiaki/remote/rudp.h` |
| HTTP sur RUDP | `lib/src/http.c` (`chiaki_send_recv_http_header_psn`) |
| Holepunch PSN | `lib/src/remote/holepunch.c` (`check_candidates`, `send_response_ps`, messages OFFER/RESULT/ACCEPT) |
| Auth PSN Remote Play | `gui/include/psnaccountid.h`, `gui/src/psntoken.cpp` |
| Bootstrap BIG/BANG/STREAMINFO | `lib/src/streamconnection.c` |
| Canal de contrôle | `lib/src/ctrl.c` |
| Découverte | `lib/src/discovery.c`, `lib/include/chiaki/discovery.h` |
| Profils vidéo | `lib/include/chiaki/video.h` |

## Règle de réutilisation

Ce dépôt est sous **AGPL-3.0** depuis l'origine, précisément pour pouvoir reprendre
du code de la référence. `src/rudp.cpp` est un portage C++ de
`lib/src/remote/rudp.c`, `src/psn_holepunch.cpp` un portage du punch de
`lib/src/remote/holepunch.c` et `src/psn_auth.cpp` reprend l'URL/scopes de
`gui/include/psnaccountid.h` (commit `43728af`). Les attributions figurent dans
`NOTICE.md`. Toute nouvelle reprise doit de la même façon rester sous AGPL-3.0 et
publier les sources correspondantes.

## Observation propre

- `docs/findings.md` : mesures sur une session réelle et métadonnées de l'application
  analysée.
- `tools/capture-app.sh` + `tools/analyze-capture.py` : capture passive et analyse.
