# Matrice protocole

`connu` = documenté dans `docs/protocol-spec.md` à partir de la référence et/ou observé.
`à vérifier` = documenté mais dépendant d'un point non confirmé sur le fil.
`à implémenter` = plus aucun inconnu bloquant.

| Sous-système | État | Détail |
| --- | --- | --- |
| Découverte DDP | connu | UDP 9302 (PS5) / 987 (PS4), versions `00030010` / `00020020` |
| Découverte SSDP/UPnP | connu | `M-SEARCH`, `WANIPConnection` (complément Internet Play) |
| Enregistrement HTTP | connu | `POST /sie/ps5/rp/sess/rgst`, corps `0x1E0` + en-tête AES-128-CFB |
| Réponse d'enregistrement | connu | `rp_key`, `rp_regist_key`, `rp_key_type`, `console_pin`, MAC, nickname |
| Transport RUDP | connu | en-tête 8 o (magic `0x244F244F`), INIT/COOKIE/SESSION/ACK/FINISH, sous-messages |
| Enregistrement PSN | connu | requête HTTP en `SESSION_MESSAGE`, réponse en `CTRL_MESSAGE`, ACK/FINISH |
| Holepunch PSN CTRL | connu | OFFER/RESULT/ACCEPT, STUN sur la socket ctrl, punch 88 o, sélection de candidat |
| Holepunch PSN DATA | à implémenter | second OFFER/punch et socket média |
| Session PSN | à implémenter | init HTTP, ctrl et Takion sur RUDP ; enregistrement déjà transporté |
| Poignée de main Takion | connu | INIT → INIT_ACK → COOKIE → COOKIE_ACK, cookie 32 o |
| En-tête Takion | connu | 16 o : tag, MAC, key_pos, chunk_type, chunk_flags, taille+4 |
| Fragmentation | connu | canal + drapeaux, `MTU−26` puis `MTU−25` |
| Chiffrement flux | connu | AES-128-CTR, clé/IV = HMAC-SHA256(ecdh_secret, …) |
| MAC | connu | 4 o, clé GMAC = SHA256(key_base ‖ iv + index×44910), rotation 45000 |
| Crypto enregistrement | connu | AES-128-CFB, `bright`/`ambassador`, aeropause |
| Schéma protobuf | **à vérifier** | table complète, mais package/tags Sony ≠ `tkproto` |
| Bootstrap BIG/BANG | connu | session_key, launch_spec base64, ECDH pub/sig |
| Négociation vidéo | connu | STREAMINFO/STREAMINFOACK, `ResolutionPayload` (w, h, en-têtes) |
| Cadence | connu | `FpsChangePayload`, `InfoPayload.min_fps/fps` |
| Débit | connu | `InfoPayload`, `ConnectionQualityPayload`, `Senkusha` |
| Paquets AV | connu | en-têtes v7/v9/v12, codecs 0/1/2 |
| Audio | connu | Opus, `AudioChannelPayload`, FEC par unité |
| Contrôle | connu | IDs `0x33`, `0xFE`, `0x4`, `0x5`, `0x36`… |
| Entrées DualSense | à vérifier | types de données 7 (rumble), 9 (pad info), 11 (triggers) |
| Sélection de profil | à vérifier | règle exacte quand plusieurs résolutions sont proposées |

Prochain jalon : valider le holepunch PSN et l'enregistrement RUDP sur une console
réelle, puis ajouter le canal DATA et la session PSN (init/ctrl/Takion sur RUDP).
