# Reflet

> *Reflet* — ta console se reflète sur le Mac. Client Remote Play PS5 local, natif,
> construit en analysant le protocole plutôt qu'en devinant.

**Statut : chaîne complète, du PIN à l'image affichée.** Transport, crypto (ECDH
secp256k1, GCM, CFB), framing Takion, canal ctrl (SESSION_ID/PIN/heartbeat),
BIG/BANG et dérivation des clés de session sont implémentés (suite de tests au vert).
Le client s'enregistre (POST PIN), monte la session, réassemble les unités AV avec
correction FEC, décode le HEVC via VideoToolbox, l'affiche dans une fenêtre Metal,
joue l'audio Opus et envoie les entrées des manettes. Détail dans `docs/PROGRESS.md`.

## Ce qui est établi (mesuré, pas supposé)

| Élément | Valeur | Origine |
| --- | --- | --- |
| Contrôle | TCP 9295 | session Asobi capturée |
| Média | UDP 9296 | idem |
| Résolution observée | 1920×1080 | `DecodedPixelBuffer` |
| Codec | HEVC | VideoToolbox (`VCPHEVC`, `AppleGVAHEVCDecoder`) |
| Format pixel | `420v` (NV12, plage vidéo, SDR) | pixel buffers |
| Fréquence (palier gratuit) | 30 fps (ΔPTS 33,00 ms) | `Last Decoded Frames` |
| Débit (1080p30 SDR) | 2,57 Mbit/s moy., pics 5,11 | `nettop` |
| Audio | Opus, profils 2/6/8/12 canaux, 48 kHz, 64–576 kbit/s | chaînes du binaire |
| Découverte | SSDP `M-SEARCH`, UPnP `WANIPConnection`, PSN | chaînes du binaire |

Extrapolation 1080p60 HDR : **9–15 Mbit/s** (voir `docs/bitrate-model.md`).

## Ce qui manque encore

`docs/PROGRESS.md` tient la liste à jour. En résumé :

- Aucune session réelle n'a encore validé la chaîne de bout en bout.
- Haptics (rumble, triggers adaptatifs) et HDR 10 bits restent à traiter.
- Le canal PSN CTRL (holepunch + STUN) et l'enregistrement RUDP sont branchés ; le
  canal DATA et la session PSN (init/ctrl/Takion sur RUDP) restent à faire.

Ce qui existe déjà ne renvoie plus d'échec générique : chaque blocage est nommé.



## Architecture

```
include/reflet/result.hpp      Result<T> + Error
include/reflet/bytes.hpp       big-endian reader
include/reflet/crypto.hpp      SHA-256, HMAC, AES-ECB/CTR/GCM/CFB, base64, hex
include/reflet/protobuf.hpp    varints + champs length-delimited
include/reflet/takion.hpp      framing, poignée de main, paquets AV
include/reflet/gkcrypt.hpp     chiffrement de session + GMAC
include/reflet/http.hpp        parsing HTTP
include/reflet/regist.hpp      enregistrement (corps + réponse)
include/reflet/rudp.hpp        SCE RUDP (Remote Play over Internet)
include/reflet/psn_holepunch.hpp  punch PSN (STUN, candidats, XOR)
include/reflet/psn_auth.hpp    URL OAuth Remote Play + scopes
include/reflet/messages.hpp    BIG / BANG / STREAMINFO / FPSCHANGE
include/reflet/transport.hpp   TCP + UDP (POSIX)
include/reflet/session.hpp     cycle de vie de session
src/                           implémentations correspondantes
tests/test_main.cpp            vérifications (crypto, protocole, RUDP, holepunch)
docs/protocol-spec.md          spécification complète du protocole
docs/protocol-matrix.md        état par sous-système
docs/PROGRESS.md               implémenté / bloqué / ordre de reprise
docs/session-log.md            journal complet de la session (analyse → implémentation)
docs/reference.md              sources examinées et règle de réutilisation
docs/findings.md               faits observés (artefact + runtime)
docs/bitrate-model.md          dérivation 30→60 fps
tools/                         capture passive et analyse (macOS)
```

Cible multiplateforme : cœur C++20 sans dépendance d'UI, backends de décodage
séparés (VideoToolbox / D3D11VA / VAAPI). Objectif produit : 1080p60 HEVC + HDR 10-bit,
puis upscale MetalFX/FSR côté client.

## Interface

`reflet --gui` ouvre une fenêtre de réglages : recherche des consoles sur le réseau,
adresse IP, account-id, PIN d'appairage, résolution (1080p/720p), FPS (60/30), débit max
et HDR. « Associer » enregistre la console, « Jouer » sauvegarde les réglages et lance la
session avec le rendu Metal.

En ligne de commande : `reflet --discover` liste les consoles, puis
`--register --pin … --account-id …`, puis `--view`. `--demo` valide rendu et manette
sans console. Pour l'appairage par PSN, clique « Ouvrir la page de connexion »,
connecte-toi, colle l'URL de redirection (elle contient `code=…`) ; le NPSSO
n'autorise pas la session Remote Play. `--psn-register --psn-token … --account-decimal
… --duid … --client-duid … --account-id …` fait le même flux en terminal.

## Build

```bash
cmake -S . -B build
cmake --build build
./build/reflet --host 192.168.1.171 --fps 60 --hdr
```

## Feuille de route

1. Établir le format de fil (référence : `chiaki-ng`, AGPL-3.0) et le consigner dans `docs/`.
2. Pairing/registration, puis dérivation des clés.
3. Framing RUDP + FEC, contrôle de congestion.
4. HEVC/Opus, entrées DualSense, horloge hôte.
5. Backends de décodage par plateforme, upscale et frame generation.

## Licence et provenance

**AGPL-3.0** (voir `LICENSE`), choix assumé pour pouvoir réutiliser la crypto
d'enregistrement, le transport RUDP et le holepunch PSN de `chiaki-ng`. Dépendance
externe : `libsecp256k1` (MIT), récupérée par CMake. Détail dans `NOTICE.md`.
