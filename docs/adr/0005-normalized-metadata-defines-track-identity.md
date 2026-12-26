# Normalized metadata defines Track identity

A **Track** is identified by the normalized combination of its title, **Album**, and ordered **Artist** credits. **Media Files** with the same **Track Identity** belong to the same **Track** automatically; path, encoding, fingerprint, and duration do not participate in identity. This makes duplicate attachment deterministic and avoids decoding audio during Library scans.

**Considered Options**: path-based identity (rejected because identical files at different paths became duplicate Tracks), exact-content hashes (rejected because different encodings of one recording have different bytes), and acoustic fingerprint plus duration matching (rejected because the Host defined normalized metadata as authoritative and wanted automatic attachment without matcher thresholds).

**Consequences**: files with intentionally identical normalized metadata are treated as one Track even if they are different masters or versions. Normalization is conservative: Unicode normalization, trimming, and case-folding, without removing meaningful words such as “remaster” or “live.” Missing required metadata is not inferred or repaired; affected files remain unmatched and receive diagnostics. Encoding-quality ranking still selects the **Preferred Media File**, but has no effect on identity. The existing path-based Library requires a breaking rebuild.
