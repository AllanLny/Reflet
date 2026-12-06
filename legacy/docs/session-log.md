# Journal de session

Reconstruction détaillée du travail mené sur `reflet` (ce n'est pas une transcription
mot pour mot, mais l'ordre réel des étapes, décisions et preuves).

## 1. Objectif

Construire un client Remote Play PS5 personnel, capable de 1080p60 voire mieux, en
partant de l'analyse d'un client tiers (Asobi) et de la référence open source.

## 2. Analyse de la cible (Asobi 2.0.1, bundle macOS)

- Bundle App Store **non chiffré** : analyse statique possible sans dump mémoire.
- Stack : SwiftUI + cœur C++, `LiveKitWebRTC` maison (mbedTLS, DTLS-SRTP).
- 55 messages `GK.takion.proto.*`, commandes `RP-*`, classes cœur :
  `TakionConnection`, `TakionCipher`, `SessionCipher`, `RemotePlayFramer`,
  `BitrateController`, `CoopHostSession` (Share Play), `VideoDecoder`, `MetalFXUpscaler`,
  `FlowFrameGenerator` (LSFG 3.1).
- 265 classes et 2 838 champs nommés extraits des métadonnées ObjC
  (`docs/findings.md` pour les valeurs).
- Limite structurelle : binaire **strippé de ses symboles applicatifs**
  (`nm | grep 5Asobi` = 0), donc décompilation ciblée impossible sans reconstruction
  lourde des métadonnées Swift.

## 3. Observation runtime (sans injection)

- Frida refusé : runtime durci, pas de `get-task-allow`, restrictions de debug actives.
- Capture passive : `log stream`, `lsof`, `nettop`.
- Session réelle observée : console `192.168.1.171`, TCP **9295**, UDP **9296**,
  **1920×1080**, **HEVC**, pixel format **`420v`** (SDR), **30 fps** (ΔPTS médian 33 ms),
  **2,57 Mbit/s** moyens (pics 5,11).
- Conclusion : 30 fps = plafond du palier gratuit d'Asobi, pas une limite réseau
  (RTT ~12 ms). Extrapolation 1080p60 HDR : 9–15 Mbit/s.

## 4. Spécification du protocole

Extraction depuis `chiaki-ng` v1.10.1 (commit `43728af`, AGPL-3.0), cloné hors du dépôt :

- découverte DDP (UDP 9302 PS5 / 987 PS4) ;
- enregistrement HTTP `POST /sie/ps5/rp/sess/rgst` (corps `0x1E0` + aeropause + AES-CFB) ;
- Takion : types de paquets, offsets MAC/key_pos, en-tête 16 o, INIT/INIT_ACK/COOKIE/COOKIE_ACK ;
- crypto : `HMAC-SHA256(ecdh_secret, …)` → clé/IV, AES-128-CTR, GMAC 4 o, rotation 45000 ;
- schéma protobuf complet (33 payloads) ;
- paquets AV v7/v9/v12 ;
- canal de contrôle (0x33 SESSION_ID, 0x4 PIN, 0x5 LOGIN, heartbeat) ;
- cadence et débit (`FpsChangePayload`, `InfoPayload`, `ConnectionQualityPayload`).

Document : `docs/protocol-spec.md`.

## 5. Décisions techniques

| Sujet | Décision | Raison |
| --- | --- | --- |
| Licence | **AGPL-3.0** | permet de réutiliser la crypto d'enregistrement de la référence |
| ECDH | `libsecp256k1` (MIT), via FetchContent | la « signature » est un HMAC, pas une ECDSA ; secp256k1 non couvert par CommonCrypto |
| FEC | implémentation propre (Cauchy RS GF(2⁸)) | Jerasure exige gf-complete ; notre version reproduit la même matrice sans dépendance |
| Décodeur | VideoToolbox | matériel, disponible sur la cible |
| Rendu | Metal + AppKit | pas de dépendance UI externe |

## 6. Implémentation, dans l'ordre

1. `bytes`, `crypto` (SHA-256, HMAC, AES-ECB, GCM/GHASH, CFB, base64, hex).
2. `protobuf`, `takion` (framing, AV parse).
3. `gkcrypt` (dérivation, CTR, GMAC).
4. `ecdh` (secp256k1, signature HMAC, secret partagé).
5. `rpcrypt` (vendored AGPL + shim EVP).
6. `http`, `regist` (corps, réponse, POST complet).
7. `ctrl` (framing 8 o, compteurs, SESSION_ID, PIN, heartbeat).
8. `session` : init HTTP → rpcrypt → ctrl → Takion → BIG → BANG → GkCrypt 2/3 →
   controller connection → STREAMINFO → ACK → AV.
9. `fec` + `FrameAssembler` (unités ordonnées, récupération par parité).
10. `video` (Annex B → AVCC, VideoToolbox, dernier `CVPixelBuffer` retenu).
11. `feedback` (état v12, événements boutons), `input` (GameController).
12. `renderer` (fenêtre + shader NV12→RGB), modes `--view` et `--demo`.
13. `discovery` (DDP 9302/987), `config` (réglages persistés) et `ui` (fenêtre AppKit :
    recherche, IP, account-id, PIN, résolution, FPS, débit, HDR, Associer/Jouer).

## 7. Vérifications

- `ctest` : 22 contrôles, 100 % au vert (SHA-256, HMAC, AES-ECB, GCM NIST, ECDH accord
  et rejet, rpcrypt, FEC encode/décode, framing, AV, protobuf, HTTP, messages, ctrl,
  feedback, corps d'enregistrement).
- Build propre depuis un dossier `build/` vide : OK, binaire 633 Ko.
- `--demo 4` : fenêtre Metal ouverte, **89 frames rendues**, entrées interrogées.
- `--gui` : fenêtre de réglages lancée.
- `--discover` : 0 console — la PS5 était injoignable (`ping` + SRCH : host down).
- Aucune console contactée : pas encore de session réelle.

## 8. Écarts et hypothèses non vérifiés

- Numéros de champ Sony (`GK.takion.proto`) supposés identiques à `tkproto`.
- BANG supposé tenir dans un datagramme unique.
- MAC entrant non vérifié.
- Réassemblage multi-fragments heuristique (premier fragment = premier reçu).
- Encodage des événements boutons repris de la référence, non validé sur console.
- HDR (10 bits, tone mapping) et haptics non traités.

## 8 bis. Analyse REA de l'enregistrement Asobi

Décompilation Ghidra du builder de requête d'enregistrement (`FUN_100603b40`,
référencé par la chaîne `Content-Length: `) :

- corps `Data(0x1e0)`, `key_0_off = body[0x18d] & 0x1f`, `key_1_off = body[0] >> 3`,
  aeropause écrite par `replaceSubrange(0xc7..0xcf)` puis `(0x191..0x199)` — identique à
  notre implémentation ;
- en-tête interne construit littéralement `"Client-Type: " + type + "\r\n" +
  "Np-AccountId: " + id + "\r\n"` ;
- **pas** de ligne dupliquée ` HTTP/1.1` après la ligne de requête ;
- ordre : `POST <path> HTTP/1.1`, `HOST`, `User-Agent`, `Connection: close`,
  `Content-Length`, `RP-Version` ;
- `User-Agent` dépend de la plateforme : `remoteplay PS5`, `remoteplay iOS`,
  `remoteplay OSX` (pas seulement Windows) ;
- `RP-Version` vaut `1.0` ou `10.0` selon la console ;
- Client-Type : constants 64 hex `dabfa2ec…` et `e4d55959…` (le 40 hex `926dd83c…`
  est une autre constante, pas celle utilisée dans ce chemin).

Corrections appliquées : suppression de la ligne dupliquée, User-Agent `remoteplay PS5`
en premier, puis Windows/macOS, et matrice complète Client-Type × identité
(7 modes × 3 UA = 21 tentatives par PIN).

## 9. Suite

1. Première session réelle : `--register` (PIN + account-id), puis `--view`.
2. Corriger les écarts observés (tags protobuf, MAC, fragmentation).
3. Haptics et HDR.
