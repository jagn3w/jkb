//! A span of time in the plain words the Work tab says it in. Pure, and shared by the rows' time lines
//! and their explanations, so the two always say a span the same way.

/** A span in plain words: "under a minute", "12 min", "3 h", "2 days". */
export function spanWords(ms: number): string {
  const m = Math.floor(Math.max(0, ms) / 60_000);
  if (m < 1) return "under a minute";
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${h} h`;
  return `${Math.floor(h / 24)} days`;
}

/** A span back from now: "3 h ago", "just now" for under a minute. */
export function spanAgo(ms: number): string {
  const w = spanWords(ms);
  return w === "under a minute" ? "just now" : `${w} ago`;
}
