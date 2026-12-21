# No outbound network calls without a user request

The app never contacts external services on its own initiative. Missing-tag recovery, fingerprint lookups, metadata APIs, and any future network calls happen only when the user explicitly requests them (for example, pressing the recovery button on the missing-tags notification). This keeps the app offline-first and privately contained on the host's network, and avoids imposing unsolicited load on public services.

**Consequences**: Enrichment that needs the network is never automatic; the missing-tags notification remains visible until the user acts on it, and the app must function without internet access.
