/** Lower-case host of a URL (IPv6 without brackets), or "" if it doesn't parse. */
export function hostOf(url: string): string {
  try {
    return new URL(url).hostname.replace(/^\[|\]$/g, "").toLowerCase();
  } catch {
    return "";
  }
}

/** Mirrors core/src/router/locality.rs closely enough for a UI hint; the core decides. */
export function looksLikeLan(host: string): boolean {
  return (
    /^(10\.|192\.168\.|169\.254\.)/.test(host) ||
    /^172\.(1[6-9]|2\d|3[01])\./.test(host) ||
    /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\./.test(host) ||
    /\.(local|lan|home\.arpa)$/.test(host) ||
    /^f[cd][0-9a-f]{2}:/.test(host) ||
    host.startsWith("fe80:")
  );
}

/** This device itself; never needs confirming. */
export function isLoopback(host: string): boolean {
  return host === "localhost" || host.endsWith(".localhost") || /^127\./.test(host) || host === "::1";
}
