/**
 * The site's logo, drawn once for every place it appears: the header and the
 * docs layout (Logo.astro) and the social cards (src/pages/og/_card.ts).
 * It is an order book seen as a ladder: three ask levels above the mid, three
 * bid levels below it, and deeper levels drawn wider. Keep it a single-colour
 * mark; each place fills it with its own text colour. The coloured version
 * is public/logo.svg.
 */
export const logo = {
  /** The drawing's box; callers size it by height and keep the ratio. */
  width: 64,
  height: 64,
  paths: [
    "M32 4h0a1 1 0 0 1 1 1v54a1 1 0 0 1 -1 1h-0a1 1 0 0 1 -1 -1v-54a1 1 0 0 1 1 -1z",
    "M36 4h22a2 2 0 0 1 2 2v3a2 2 0 0 1 -2 2h-22a2 2 0 0 1 -2 -2v-3a2 2 0 0 1 2 -2z",
    "M36 14h14a2 2 0 0 1 2 2v3a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-3a2 2 0 0 1 2 -2z",
    "M36 24h6a2 2 0 0 1 2 2v3a2 2 0 0 1 -2 2h-6a2 2 0 0 1 -2 -2v-3a2 2 0 0 1 2 -2z",
    "M22 33h6a2 2 0 0 1 2 2v3a2 2 0 0 1 -2 2h-6a2 2 0 0 1 -2 -2v-3a2 2 0 0 1 2 -2z",
    "M14 43h14a2 2 0 0 1 2 2v3a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-3a2 2 0 0 1 2 -2z",
    "M6 53h22a2 2 0 0 1 2 2v3a2 2 0 0 1 -2 2h-22a2 2 0 0 1 -2 -2v-3a2 2 0 0 1 2 -2z",
  ],
};
