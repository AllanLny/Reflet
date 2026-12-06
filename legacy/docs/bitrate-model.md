# Modèle de débit

Mesure de référence : session 1080p30 SDR HEVC, 30 secondes, `nettop`.

```
octets       9 644 315 sur 30 s
moyenne      2,572 Mbit/s
médiane      1,61 Mbit/s par intervalle de 5 s
pics         5,11 Mbit/s
bpp          0,0413 bit/pixel/image   (2,57e6 / (1920·1080·30))
```

Le débit est adaptatif : les intervalles alternent ~1,6 et ~5,1 Mbit/s selon la scène.

## Extrapolation

Formule : `débit = bpp × largeur × hauteur × fps` (+ marge HDR).

| Scénario | bpp | Moyenne | Pics |
| --- | --- | --- | --- |
| 1080p30 SDR (mesuré) | 0,041 | 2,57 | 5,1 |
| 1080p60 SDR, même qualité | 0,041 | ~5,1 | ~9 |
| 1080p60 SDR, gain temporel HEVC ×0,85 | 0,035 | ~4,4 | ~8 |
| 1080p60 HDR, même qualité (+25 %) | 0,052 | ~6,4 | ~12 |
| 1080p60 HDR, qualité correcte | 0,070 | ~8,7 | ~16 |
| 1080p60 HDR, qualité élevée | 0,090–0,120 | ~11–15 | ~20–27 |

## Budget pour le client

- **15 Mbit/s soutenus, 25 Mbit/s de marge** pour les pics.
- Décodeur capable d'absorber 20–25 Mbit/s sans images perdues.
- Wi-Fi 5 GHz : viser ~30 Mbit/s réellement disponibles ; LAN gigabit : sans objet.
- Audio : 64–576 kbit/s selon les canaux, négligeable devant la vidéo.

## Réserves

- Le 0,041 bpp mesuré correspond probablement à un plafond du palier gratuit de
  l'application analysée, pas à une qualité de référence.
- La console peut baisser résolution **et** débit sur lien faible, puis remonter.
- Un vrai HDR exige 10 bits (`xf20`/P010 côté VideoToolbox), pas `420v`.
