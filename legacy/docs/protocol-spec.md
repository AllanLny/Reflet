# Spécification du protocole Remote Play PS5

Faits extraits de la référence `chiaki-ng` v1.10.1 (commit `43728af`, AGPL-3.0) et
recoupés avec l'observation d'Asobi. **Aucun code n'est copié** : ce document décrit
des structures et des algorithmes, pas des implémentations.

Deux écarts à garder en tête :

- chiaki-ng nomme le paquet protobuf `tkproto` / `TakionMessage` ; Asobi embarque
  `GK.takion.proto.*`. Les **numéros de champ peuvent différer** : vérifier sur le fil
  avant de figer notre schéma.
- Les valeurs observées (1080p30, 420v) reflètent le palier gratuit d'Asobi, pas le
  maximum du protocole.

## 1. Séquence d'une session

```
1. Découverte locale (UDP 9302 PS5 / 987 PS4, protocole DDP)
   ou découverte PSN par compte
2. Enregistrement si nécessaire (HTTP POST, TCP 9295)
3. Ouverture UDP 9296 + poignée de main Takion (INIT/INIT_ACK/COOKIE/COOKIE_ACK)
4. BIG  ->  BANG            (clé de session, launch spec, ECDH)
5. STREAMINFO <- STREAMINFO (profils vidéo, en-têtes audio)
6. STREAMINFOACK ->
7. Flux AV (paquets 2/3) + contrôle (0) + congestion (5) + feedback (1/6)
```

Quand la console est jointe par PSN (« Remote Play over Internet »), les échanges
HTTP d'enregistrement, d'init et de ctrl passent par un socket UDP holepunch et sont
encapsulés en RUDP (§11) au lieu de TCP 9295/9296. Le client implémente le canal
CTRL, l'enregistrement et son envoi RUDP ; l'init et le ctrl de session PSN restent à
faire.

## 2. Découverte

| Élément | PS4 | PS5 |
| --- | --- | --- |
| Port UDP | 987 | 9302 |
| Version de protocole | `00020020` | `00030010` |

Le datagramme de découverte porte une commande, la version de protocole et un
`user_credential` ; pour le réveil, ce champ contient la clé d'enregistrement
interprétée en hexadécimal. La réponse décrit l'hôte : adresse, version système,
version de protocole, nom, type, identifiant, titre et nom du jeu en cours.

Asobi utilise en plus SSDP (`M-SEARCH * HTTP/1.1`, `ST: upnp:rootdevice`) et UPnP
`WANIPConnection` pour l'Internet Play ; ce sont des compléments, pas le cœur.

## 3. Enregistrement (PIN)

```
POST /sie/ps5/rp/sess/rgst HTTP/1.1     (PS5)
POST /sie/ps4/rp/sess/rgst HTTP/1.1     (PS4 >= 10)
POST /sce/rp/regist HTTP/1.1            (PS4 8/9)

Host: <ip-locale>
User-Agent: remoteplay Windows
Connection: close
Content-Length: <n>
RP-Version: <version cible>            (PS4 >= 9 et PS5)
```

Corps :

- `0x1E0` octets de remplissage (aléatoire, « A » acceptable).
- `aeropause` (16 octets) répartie : 8 octets à `0xC7`, 8 octets à `0x191`.
- `key_0_off = corps[0x18D] & 0x1F`, `key_1_off = corps[0] >> 3`.
- En-tête interne à `0x1E0`, chiffré **AES-128-CFB** avec compteur 0 :
  - `Client-Type: <identifiant client>\r\n`
  - `Np-Online-Id: <online id>\r\n` **ou** `Client-Type` + identifiant de compte
    encodé base64 (8 octets → 16 caractères).

Réponse → hôte enregistré : `rp_key` (16), `rp_regist_key` (16, sert de secret de
session), `rp_key_type`, `console_pin`, `server_mac` (6), `server_nickname` (32),
ainsi que SSID/BSSID/clé/nom du point d'accès.

## 4. Transport Takion (UDP 9296)

Le premier octet d'un datagramme porte le type dans son quartet bas.

| Type | Valeur | Offset MAC | Offset key_pos |
| --- | --- | --- | --- |
| CONTROL | 0 | 5 | 9 (0x9) |
| FEEDBACK_HISTORY | 1 | — | — |
| VIDEO | 2 | 10 (0xA) | 14 (0xE) |
| AUDIO | 3 | 10 (0xA) | 14 (0xE) |
| HANDSHAKE | 4 | — | — |
| CONGESTION | 5 | 7 | 11 (0xB) |
| FEEDBACK_STATE | 6 | — | — |
| CLIENT_INFO | 8 | — | — |

En-tête de message, 16 octets :

| Offset | Taille | Champ |
| --- | --- | --- |
| 0 | 4 | tag (big-endian) |
| 4 | 4 | MAC/GMAC |
| 8 | 4 | key_pos bas (big-endian) |
| 0xC | 1 | chunk_type |
| 0xD | 1 | chunk_flags |
| 0xE | 2 | taille de charge utile + 4 (big-endian) |

Types de chunk : `0` DATA, `1` INIT, `2` INIT_ACK, `3` DATA_ACK, `0xA` COOKIE,
`0xB` COOKIE_ACK.

Poignée de main :

1. **INIT** : `tag`, `a_rwnd = 0x19000`, flux sortants `0x64`, flux entrants `0x64`,
   `initial_seq_num`.
2. **INIT_ACK** : mêmes champs + `tag` distant + `cookie` de 32 octets.
3. **COOKIE** : renvoi du cookie.
4. **COOKIE_ACK** : fin.

Contraintes validées : `tag` distant non nul, flux sortants ≤ 100, flux entrants ≥ 100.
Réémission jusqu'à 3 fois, attente 5 s.

Messages de données : canal `u16`, drapeaux de fragmentation, numéro de séquence `u32`.
Un gros message (BIG) est fragmenté à `MTU − 26` (premier fragment) puis `MTU − 25`,
le dernier portant le drapeau de fin.

Congestion : paquet de 15 octets (`word_0`, `received`, `lost`) de type 5.

## 5. Crypto

### Session (GK)

```
data      = 0x01 || index || 0x00 || handshake_key[32] || 0x01 || 0x00
hmac      = HMAC-SHA256(key = ecdh_secret, data)          // 32 octets
key_base  = hmac[0..16]
iv        = hmac[16..32]
```

- Chiffrement du flux : **AES-128-CTR** avec `key_base`, positionnée par `key_pos`
  (32 bits bas dans le paquet, 64 bits côté état). Le déchiffrement et le chiffrement
  sont la même opération.
- MAC : 4 octets par paquet, calculés sur la clé GMAC courante.
- Clé GMAC : `SHA256(key_base || (iv + index × 44910))`, puis XOR des deux moitiés de
  16 octets.
- Rotation : la clé GMAC se renouvelle tous les `45000` octets (`44910` pour l'IV).

Ces noms correspondent exactement aux champs relevés dans Asobi :
`SessionCipher{encKey, ivSeed, ivHmacKey}`, `TakionCipher{keyBase, gmacKey, ivLow, ivHigh}`.

### Enregistrement (RP)

- `bright` = clé AES-128 (dérivée du PIN pour PS4 < 10), `ambassador` = secret local.
- Chiffrement du corps interne en **AES-128-CFB**, IV dérivé d'un compteur.

## 6. Schéma des messages (`TakionMessage`)

Champ `type` = 1 (enum) ; chaque payload occupe son propre numéro de champ.

| Type | Tag | Payload |
| --- | --- | --- |
| BIG | 0 | champ 2 |
| BANG | 1 | champ 3 |
| INFO | 2 | champ 4 |
| HEARTBEAT | 3 | — |
| PACKETLOSS | 4 | champ 5 |
| CORRUPTFRAME | 5 | champ 6 |
| CURSOR | 6 | champ 8 |
| TIMER | 7 | champ 9 |
| DISCONNECT | 8 | champ 10 |
| LOG | 9 | champ 11 |
| HEADERREQUEST | 10 | champ 12 |
| DEBUG | 11 | champ 13 |
| SENKUSHA | 12 | champ 14 |
| STREAMINFO | 13 | champ 15 |
| STREAMINFOACK | 14 | — |
| XMBCOMMAND | 15 | champ 16 |
| CONNECTIONQUALITY | 16 | champ 17 |
| CLIENTMETRIC | 17 | champ 18 |
| PLAYTIMELEFT | 18 | champ 19 |
| SERVERMESSAGE | 19 | champ 20 |
| FPSCHANGE | 20 | champ 21 |
| CONTROLLERCONNECTION | 21 | champ 22 |
| CLIENTINFO | 22 | champ 23 |
| VIDEOCAPTURE | 23 | champ 24 |
| AUDIOCAPTURE | 24 | champ 25 |
| IDRREQUEST | 25 | — |
| GKTRACE | 26 | champ 26 |
| PERIODICTIMESTAMP | 27 | champ 27 |
| SERVERSETTINGS | 28 | champ 28 |
| DIRECTMESSAGE | 29 | champ 29 |
| MICCONNECTION | 30 | champ 30 |
| TAKIONPROTOCOLREQUEST | 31 | champ 31 |
| TAKIONPROTOCOLREQUESTACK | 32 | champ 32 |

Payloads qui portent la négociation :

| Message | Champs (numéro : nom) |
| --- | --- |
| `BigPayload` | 1 `client_version`, 2 `session_key`, 3 `launch_spec` (base64), 4 `encrypted_key`, 5 `ecdh_pub_key`, 6 `ecdh_sig` |
| `BangPayload` | 1 `server_version`, 2 `token`, 3 `encrypted_key_accepted`, 4 `version_accepted`, 5 `session_key`, 6 `extended_info`, 8 `ecdh_pub_key`, 9 `ecdh_sig` |
| `InfoPayload` | 1 `effective_bw`, 2 `bitrate`, 3 `min_bitrate`, 4 `target_bitrate`, 5 `corrupt_frame_freq`, 6 `mtu`, 7 `fps`, 8 `monitor_interval`, 11 `timeout_interval`, 12 `min_resume_quality`, 13 `min_fps` |
| `ResolutionPayload` | 1 `width`, 2 `height`, 3 `video_header` (VPS/SPS/PPS) |
| `AudioChannelPayload` | 1 `audio_channel_type`, 2 `audio_header`, 3 `is_raw_pcm` |
| `StreamInfoPayload` | 1 `resolution[]`, 2 `audio_header`, 6 `congestion_control_interval`, 7 `audio_channel[]` |
| `FpsChangePayload` | 1 `fps` |
| `ConnectionQualityPayload` | 1 `target_bitrate`, 2 `upstream_bitrate`, 3 `upstream_loss`, 5 `rtt`, 6 `loss` |
| `ControllerConnectionPayload` | 1 `controller_id`, 2 `connected`, 3 `controller_type` (0..7 : NOTSET, DS3, DS4, VITA, XINPUT, MOBILE, DUALSENSE, VR2SENSE) |
| `ClientInfoPayload` | 1 `session_key`, 2 `gcm_tag`, 3 `key_pos` |
| `VideoCapturePayload` | 1 `server_side`, 2 `idr_period` |
| `ServerSettingsPayload` | 1 `idr_period`, 2 `send_periodic_timestamp` |
| `SenkushaPayload` | 1 `command` (ECHO 0, MTU 1, BANDWIDTH 3, CLIENT_MTU 4) + sous-message |
| `TakionProtocolRequestPayload` | 1 `supported_takion_versions[]` |

`Head` visible depuis Asobi et cohérent : `_streamInfoPayload`, `_fpsChangePayload`,
`_bitrateChange`, `_hdrSettings`, `_connectionQualityPayload`.

## 7. Paquets AV (types 2 et 3)

| Version | En-tête vidéo | En-tête audio |
| --- | --- | --- |
| v7 | `0x12` + `0x3` (+ `0x3` si NALU info) | `0x12` |
| v9 | `0x17` | `0x12` |
| v12 | `0x17` | `0x13` |

Le bit 4 du premier octet indique la présence des structures NALU.

| Offset | Champ |
| --- | --- |
| 1 | `packet_index` u16 BE |
| 3 | `frame_index` u16 BE |
| 5 | champs compactés : `unit_index` (21 bits), `units_in_frame_total` (11 bits), `units_in_frame_fec` (10 bits) |
| 9 | `codec` (0 H.264, 1 H.265, 2 H.265 HDR) |
| 10 | inconnu (u32) |
| 14 | `key_pos` u32 BE |
| 0x12 | (vidéo) `word_at_0x18` u16 BE, `adaptive_stream_index` (3 bits hauts de l'octet suivant) |

Pour l'audio, `units_in_frame_fec` porte trois valeurs : taille d'unité (haut 8 bits),
nombre d'unités source (bits 0-3), nombre d'unités FEC (bits 4-7).

## 8. Canal de contrôle (type 0)

| Message | ID |
| --- | --- |
| SESSION_ID | 0x33 |
| HEARTBEAT_REQ | 0xFE |
| HEARTBEAT_REP | 0x1FE |
| LOGIN_PIN_REQ | 0x4 |
| LOGIN_PIN_REP | 0x8004 |
| LOGIN | 0x5 |
| GOTO_BED | 0x50 |
| KEYBOARD_ENABLE | 0xD |
| KEYBOARD_ENABLE_TOGGLE | 0x20 |
| KEYBOARD_OPEN | 0x21 |
| KEYBOARD_CLOSE_REMOTE | 0x22 |
| KEYBOARD_TEXT_CHANGE_REQ | 0x23 |
| KEYBOARD_TEXT_CHANGE_RES | 0x24 |
| KEYBOARD_CLOSE_REQ | 0x25 |
| ENABLE_DUALSENSE_FEATURES | 0x13 |
| GO_HOME | 0x14 |
| DISPLAYA | 0x1 |
| DISPLAYB | 0x16 |
| MIC_CONNECT | 0x30 |
| MIC_TOGGLE | 0x36 |
| DISPLAY_DEVICES | 0x910 |
| SWITCH_TO_STREAM_CONNECTION | 0x34 |

Réponse de login : `0x0` succès, `0x1` PIN incorrect. L'échange de PIN passe par
`LOGIN_PIN_REQ`/`LOGIN_PIN_REP` avec les octets du PIN saisis sur la console.

## 9. Négociation vidéo et débit

- Le client demande des profils via `STREAMINFO` (liste de `ResolutionPayload` avec
  largeur, hauteur et en-têtes VPS/SPS/PPS) ; la console choisit et répond avec ses
  propres profils + en-têtes audio.
- `FPSCHANGE` permet d'ajuster la cadence en cours de session.
- `InfoPayload` et `ConnectionQualityPayload` portent le débit effectif, la cible, le
  minimum, le RTT et la perte.
- `Senkusha` sert à la mesure de MTU et de bande passante (ECHO, MTU, BANDWIDTH).

Valeurs de référence observées sur une session réelle : 1920×1080, H.265, NV12 `420v`,
30 fps, 2,57 Mbit/s. Cible de ce client : 1920×1080, H.265 HDR (codec 2), 60 fps,
9–15 Mbit/s.

## 10. Points à vérifier sur le fil

1. Numéros de champ réels du proto Sony (`GK.takion.proto`) vs `tkproto`.
2. Version Takion négociée (`TakionProtocolRequest`).
3. Sélection de profil quand plusieurs résolutions sont proposées.
4. Séquence exacte de `CLIENTINFO`/`GCM_TAG` avant l'activation du chiffrement.
5. Rôle exact des 4 octets inconnus à l'offset 10 des paquets AV.

## 11. RUDP (Remote Play over Internet)

Les échanges qui utilisent TCP en local (enregistrement, init de session, ctrl) sont
encapsulés dans SCE RUDP lorsque la console est jointe par PSN sur un socket UDP
holepunch. Portage de référence : `chiaki-ng` `lib/src/remote/rudp.c` et
`lib/src/http.c` (`chiaki_send_recv_http_header_psn`).

En-tête de 8 octets :

| Offset | Taille | Champ |
| --- | --- | --- |
| 0 | 2 | taille (BE) : quartet haut `0xC`, 12 bits bas = 8 + taille des données |
| 2 | 4 | constante `0x244F244F` |
| 6 | 2 | type (BE) |
| 8 | n | données |

La taille ne couvre que l'en-tête et les données du message courant. Un sous-message
peut suivre les données ; il a son propre en-tête et sa propre taille. Le sous-type
utilisé par les attentes est l'octet de poids fort du type (`0xD0` pour
`INIT_RESPONSE`, `0xA0` pour `COOKIE_RESPONSE`, `0x02`/`0x06` pour `CTRL_MESSAGE`,
`0xC0` pour `FINISH`).

| Type | Valeur |
| --- | --- |
| `INIT_REQUEST` | `0x8030` |
| `INIT_RESPONSE` | `0xD000` |
| `COOKIE_REQUEST` | `0x9030` |
| `COOKIE_RESPONSE` | `0xA030` |
| `SESSION_MESSAGE` | `0x2030` |
| `CTRL_MESSAGE` | `0x0230` |
| `ACK` | `0x2430` |
| `STREAM_CONNECTION_SWITCH_ACK` | `0x242E` |
| `FINISH` | `0xC000` |

Compteurs : chaque message de données commence par un compteur local u16 BE. Le
compteur à acquitter est `compteur reçu + 1`.

Séquence d'enregistrement PSN :

1. `INIT_REQUEST` (14 o : compteur, `0B 01 01 00 01 00`, header u32, `05 82`) →
   `INIT_RESPONSE`. Les octets de l'`INIT_RESPONSE` après le compteur et les 6 octets
   fixes servent de cookie pour l'étape suivante.
2. `COOKIE_REQUEST` (compteur, `0B 01 01 00 01 00`, header, `05 82`, cookie) →
   `COOKIE_RESPONSE` ; son compteur + 1 devient le compteur distant.
3. `SESSION_MESSAGE` (compteur local, compteur distant) contenant un `CTRL_MESSAGE`
   (même compteur local, requête HTTP complète : en-tête + corps chiffré) →
   `CTRL_MESSAGE` (compteur, réponse HTTP).
4. `ACK` (compteur courant, compteur distant, `00 92`) → `FINISH`.

Chaque étape est réémise jusqu'à 3 fois avec une attente de 1 s. L'enregistrement
PSN utilise le même corps et le même chiffrement que l'enregistrement TCP, avec
`RpCrypt::registration_psn` et les données `customData1`/`data1`/`data2` publiées par
la session PSN.

## 12. Holepunch PSN (canal contrôle)

Le canal UDP de contrôle est établi par échange de messages de session PSN puis par
punch UDP direct vers les candidats de la console.

### Messages de session

Le payload porte `ver=1.0, type=text, body=<json>`. Le corps JSON a la forme :

```
{"action":"OFFER|RESULT|ACCEPT","reqId":N,"error":0,"connRequest":{...}}
```

`connRequest` contient :

| Champ | Détail |
| --- | --- |
| `sid` / `peerSid` | identifiants de session locaux/distants (16 bits utiles) |
| `skey` | clé de session, base64 de 16 octets (zéros pour l'appairage) |
| `natType` | 2 pour un OFFER, 0 pour un ACCEPT |
| `candidate[]` | `type` (`LOCAL`, `STATIC`, `STUN`, `DERIVED`), `addr`, `mappedAddr`, `port`, `mappedPort` |
| `localHashedId` | hash local de 20 octets, base64 (vide dans un ACCEPT) |
| `localPeerAddr` | `{"accountId":"<decimal>","platform":"REMOTE_PLAY"}` |

### Jeton et session PSN

Le jeton OAuth doit être obtenu pour le client Remote Play
(`client_id=ba495a24-818c-472b-b12d-ff231c1b5745`) avec les scopes
`psn:clientapp referenceDataService:countryConfig.read
pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update`
et un `duid` de client stable dans l'URL d'autorisation. Un jeton NPSSO mobile
(`psn:mobile.v2.core`) ne suffit pas pour le holepunch.

La session PSN est créée, puis supprimée (DELETE `.../members/me`) après usage, après
échec et au démarrage suivant si un ID a été persisté. Sinon la console reste attachée
à une ancienne session et ne rejoue pas correctement join, `customData1` ou OFFER.

### Séquence du canal CTRL

1. Join du client dans la session, puis commande `remotePlay`.
2. Join de la console et publication de `customData1`.
3. La console envoie son OFFER ; le client l'ACK (`RESULT`, même `reqId`) puis envoie
   son OFFER ciblé (`peerSid=0`).
4. Sur l'ACK de cet OFFER (`RESULT`, `reqId` = notre reqId), punch des candidats.
5. ACCEPT avec le candidat sélectionné, puis ACK de l'ACCEPT console.
6. Le canal DATA est un second punch, avec une seconde socket : non implémenté ici.

Le champ `localPeerAddr` peut être vide dans certains messages console
(`"localPeerAddr":,`), ce qui casse un parseur JSON strict ; il faut le réparer en
insérant `{}`.

### Paquets punch

Paquets UDP de 88 octets.

Requête (`MSG_TYPE_REQ = 0x06000000`) :

| Offset | Taille | Champ |
| --- | --- | --- |
| 0x00 | 4 | type `0x06000000` |
| 0x04 | 20 | `hashed_id_local` |
| 0x24 | 20 | `hashed_id_console` |
| 0x44 | 2 | `sid_local` (BE) |
| 0x46 | 2 | `sid_console` (BE) |
| 0x4b | 5 | `request_id` aléatoire |

Réponse (`MSG_TYPE_RESP = 0x07000000`) : mêmes champs, puis

| Offset | Taille | Champ |
| --- | --- | --- |
| 0x4b | 5 | `request_id` de la requête reçue |
| 0x50 | 4 | `sid_local` puis `sid_console`, XORés avec les 4 octets de l'IP console |
| 0x54 | 2 | `sid_local` XORé avec le port console (BE) |

L'écriture de `sid_console` à `0x52` précède le XOR de `0x50..0x53` : les octets
`0x52..0x53` finissent donc XORés avec les octets 2 et 3 de l'IP console.

Sélection : la requête est envoyée à chaque candidat ; toute requête console reçue
est confirmée vers sa source ; le premier RESP dont le `request_id` correspond
sélectionne la source, et la socket est connectée à cette adresse. La console peut
ensuite envoyer une requête tardive, à confirmer de la même façon.

### STUN

Le Binding Request STUN doit partir de la **même socket** que celle offerte au
console (LOCAL et STUN) : sinon le port public annoncé ne correspond pas à la
traduction NAT réelle. Le XOR-MAPPED-ADDRESS (attribut `0x0020`) donne l'IP et le
port publics à annoncer.

Limites de l'implémentation actuelle : IPv4 seulement, un seul serveur STUN, pas
d'UPnP ni de port guessing pour les NAT symétriques. Le canal DATA et la session PSN
complète (init/ctrl/Takion sur RUDP) restent à faire.
