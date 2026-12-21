# Media files are never modified

The app treats a **Library**'s local folder as read-only input: it never writes, renames, or deletes **Media Files**, and never writes tags back into them. Any repaired or derived metadata — normalized genres, sonic analysis, lyric keywords, corrected tags — is stored in the app's own storage instead.

**Considered Options**: writing corrected tags back into files (rejected: the host's original files must stay untouched and portable, and a bug must never be able to corrupt the library).

**Consequences**: Other players won't see metadata the app enriches, and rescans must reconcile files against app-stored metadata without assuming file contents changed.
