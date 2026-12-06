# Faits établis

Trois sources, à ne pas confondre :

1. **Artefact** — métadonnées lisibles dans le binaire Asobi 2.0.1 (Mach-O universel,
   non chiffré, symboles applicatifs strippés).
2. **Runtime passif** — session réelle observée sur le réseau local, sans injection.
3. **Déduction** — calcul à partir de (1) et (2), marqué comme tel.

## Artefact

| Fait | Valeur |
| --- | --- |
| Classes Swift enregistrées ObjC | 265 classes, 2 838 champs nommés |
| Cœur protocole | `TakionConnection` (114 champs), `TakionCipher`, `SessionCipher`, `RemotePlayFramer` |
| Messages protobuf | 55 types `GK.takion.proto.*` (`TakionMessage`, `ResolutionPayload`, `FpsChangePayload`, `BitratePayload`, `StreamInfoPayload`, `CongestionControlCoordinatorPayload`…) |
| Commandes | `RP-Auth`, `RP-Key`, `RP-Nonce`, `RP-Regis*`, `RP-SupportCmd`, `RP-StreamingType`, `RP-StartBitrate` |
| Crypto | `SessionCipher{encKey, ivSeed, ivHmacKey}`, `TakionCipher{keyBase, gmacKey, ivLow, ivHigh, ecb}` |
| Framing | `RemotePlayFramer{minimumMessageLength, maximumMessageLength, messageLength, messageType}` |
| Audio | `PSOpusEncoder`, profils 2/6/8/12 canaux, 48 kHz, 64–576 kbit/s, `fecMode` |
| Découverte | SSDP `M-SEARCH`, UPnP `WANIPConnection:1/2`, commande PSN `remotePlay` |

## Runtime (session locale, console 192.168.1.171)

| Mesure | Valeur | Preuve |
| --- | --- | --- |
| Contrôle | TCP 9295 ESTABLISHED | `lsof` |
| Média | UDP 9296 | `lsof` |
| Résolution | 1920×1080 uniquement | `DecodedPixelBuffer` |
| Codec | HEVC | `VCPHEVC`, `AppleGVAHEVCDecoder` |
| Pixel format | `420v` (NV12 plage vidéo, 8 bits) | pixel buffers |
| Fréquence | 30 fps (ΔPTS médian 33,00 ms, n=57) | `Last Decoded Frames` |
| Débit | 2,57 Mbit/s moy., 1,52–5,11 par 5 s | `nettop -P -p <pid>` |
| HDR | non configuré, pas de 10 bits | defaults de l'app |
| RTT local | ~12 ms | log QUIC |

Profil = palier gratuit de l'app analysée (1080p/30/SDR). Ce n'est pas une limite
réseau : le lien est à ~12 ms et 2,57 Mbit/s.

## Limites

- Aucun nom de fonction Swift applicatif n'est récupérable (binaire strippé).
- Le format de fil Takion n'est pas déduit de l'artefact : seuls les noms de messages
  et les champs de structures sont connus.
- L'observation s'arrête aux journaux système et aux sockets ; pas d'accès aux variables
  internes (application durcie, attach refusé).
