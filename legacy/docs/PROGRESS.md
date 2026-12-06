# État d'implémentation

## Fait, compilé et testé

`ctest` : 1 suite, 100 % au vert.

| Module | Contenu |
| --- | --- |
| `bytes`, `crypto` | big-endian, SHA-256, HMAC, AES-ECB, GCM/GHASH, CFB, base64, hex |
| `protobuf`, `takion` | varints, framing Takion, parsing AV v9/v12 |
| `gkcrypt` | dérivation clé/IV, keystream CTR, rotation GMAC, tag GCM |
| `ecdh` | secp256k1, clé publique SEC1, signature HMAC, secret partagé |
| `rpcrypt` | bright/ambassador, aeropause, CFB d'enregistrement (vendored AGPL) |
| `http` | parsing des en-têtes et réponses |
| `ctrl` | en-tête 8 o, chiffrement par compteurs, SESSION_ID, heartbeat, PIN, login |
| `messages` | BIG, BANG, STREAMINFO, FPSCHANGE |
| `transport` | TCP (connect, send, recv_head, recv_exact) + UDP (connect, bind, send_to, recv_from, connect_peer) |
| `rudp` | trame SCE RUDP (en-tête 8 o, `0x244F244F`), INIT/COOKIE/SESSION/ACK/FINISH, compteurs et sous-messages, 3 essais × 1 s |
| `psn_holepunch` | paquets punch 88 o (REQ `0x06000000` / RESP `0x07000000`), confirmation XOR IP/port, STUN sur la socket ctrl, sélection de candidat et connexion |
| `psn_auth` | URL OAuth Remote Play (client `ba495a24…`), quatre scopes, validation du JWT |
| `psn session` | `psn_session_id` persisté, suppression au démarrage, après échec et en fin d'appairage |
| `feedback` | état v12 (0x1c, gyro/accel neutres, quaternion identité, sticks BE), événements boutons/triggers, paquets type 6 et type 1 |
| `input` | GameController (macOS) : boutons, sticks, gâchettes, pad |
| `discovery` | SRCH DDP sur 9302/987, parsing des réponses (nom, type, id, veille) |
| `ui` | fenêtre AppKit : découverte, appairage, réglages qualité, lancement |
| `renderer` | **Metal** : fenêtre AppKit, `CAMetalLayer`, conversion NV12→RGB (shader compilé au démarrage) |
| `fec` | Cauchy Reed-Solomon GF(2^8) autonome (même matrice que la référence), encode/décode avec effacements |
| `video` | `FrameAssembler` (unités ordonnées), Annex B → AVCC, décodeur **VideoToolbox** (HEVC VPS/SPS/PPS → format, session de décodage, compteur de frames) |
| `regist` | corps `0x1E0` + aeropause, POST `/sie/ps5/rp/sess/rgst`, déchiffrement et parsing de la réponse ; variante PSN sur RUDP (`register_console_psn`, surcharge `UdpSocket&`) |
| `session` | init HTTP → rpcrypt → ctrl SESSION_ID → Takion → BIG → BANG → GkCrypt 2/3 → controller connection → STREAMINFO → ACK |

Le RUDP (`src/rudp.cpp`) est un portage C++ de `chiaki-ng`
`lib/src/remote/rudp.c` (AGPL-3.0, voir `NOTICE.md`). `Rudp` prend un
`RudpTransport` : `UdpSocketTransport` pour une socket connectée réelle, un
transport mémoire pour les tests. La trame, les compteurs, la descente des
sous-messages et les 3 essais × 1 s sont couverts par la suite.
`registration_over_rudp` enchaîne INIT → COOKIE → SESSION_MESSAGE (requête HTTP) →
CTRL_MESSAGE (réponse HTTP) → ACK → FINISH, puis déchiffre la réponse.

Le login PSN doit utiliser l'URL Remote Play de chiaki (`src/psn_auth.cpp` :
client `ba495a24…`, quatre scopes, `duid` client). L'UI impose le code de redirection
obtenu via « Ouvrir la page de connexion » ; le NPSSO mobile n'est pas compatible avec
Remote Play. Le JWT est contrôlé avant de créer une session.

La session PSN est suivie par `psn_session_id` dans la config : elle est supprimée au
démarrage suivant, à chaque échec (garde RAII) et après l'appairage, pour éviter que la
console reste attachée à une session précédente.

Le canal CTRL du holepunch PSN (`src/psn_holepunch.cpp`, porté de
`holepunch.c`, AGPL-3.0) est branché dans `psn_remote_play_data` :

1. une seule `UdpSocket` est ouverte et STUN est découvert **sur cette socket** ;
2. join client (15 s), commande remotePlay, puis join console + `customData1` (30 s) ;
3. attente de l'OFFER console (30 s), ACK `RESULT`, puis OFFER ciblé (`peerSid=0`) ;
4. ACK de notre OFFER, punch des candidats (REQ/RESP 88 o, confirmation XOR) ;
5. ACCEPT, ACK de l'ACCEPT console, puis drain des requêtes punch tardives ;
6. la socket connectée est retournée dans `PsnRemotePlayData::ctrl_socket` et
   `register_console_psn` y envoie l'enregistrement (`input.host` = IP locale).

Après BANG, la session enchaîne :
- `CONTROLLER_CONNECTION` (DualSense, canal 1)
- réception `STREAMINFO` (profils + en-tête audio), DATA_ACK
- `STREAMINFOACK` (canal 9)
- `run_stream(n)` : réception des paquets AV, décryptage `key_pos + 16`, extraction des frames

Chaîne de session implémentée de bout en bout jusqu'à BANG :

1. `GET /sie/ps5/rp/sess/init` → `RP-Nonce`
2. `RpCrypt::auth(nonce, morning)`
3. canal ctrl 9295 → `SESSION_ID` (avec PIN/heartbeat si demandés)
4. Takion 9296 : INIT/INIT_ACK/COOKIE/COOKIE_ACK
5. BIG : launch spec JSON, ECDH pub + HMAC, fragmentation MTU
6. BANG : vérification HMAC distante, dérivation du secret, `GkCrypt` local=2 / remote=3

## Hypothèses non vérifiées sur console

- BANG supposé tenir dans un seul datagramme (pas de réassemblage multi-fragments).
- Réponse d'enregistrement PSN supposée tenir dans un seul `CTRL_MESSAGE` (≤ 1500 o).
- Séquence holepunch PSN (OFFER/RESULT/ACCEPT) alignée sur `chiaki-ng`, pas encore
  validée sur une console réelle.
- Holepunch limité à IPv4, un seul serveur STUN, sans UPnP ni port guessing.
- MAC entrant non vérifié (on ne rejette pas un paquet à MAC invalide).
- `tag` INIT à 0, `client_version` BIG à 12.
- Champ `key_pos` des paquets CONTROL remis à zéro avant calcul du MAC, comme la référence.

## Reste à faire

| Étape | Détail |
| --- | --- |
| Vérification console | enregistrement aligné sur Asobi (REA) ; test réel en attente d'une console joignable |
| Socket PSN DATA | second OFFER/punch avec une seconde socket ; le canal CTRL et l'enregistrement RUDP sont faits |
| Session PSN | init HTTP, ctrl et Takion sur RUDP (le canal CTRL et l'enregistrement sont prêts) |
| Haptics | rumble et triggers adaptatifs (réception des paquets 7/9/11 et restitution CoreHaptics) |
| HDR | shader 10 bits et tone mapping |

## Vérifié à l'exécution

```
reflet --host 127.0.0.1 --regist-key 0011…eeff --rp-key 2233…ffff
console   127.0.0.1 (tcp 9295, udp 9296)
mode      1920x1080 @ 60 fps, HDR, max 15000 kbps
connect   io: Connection refused
```
