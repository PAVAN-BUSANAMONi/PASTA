# DRM and protected-playback boundary

PASTA supports three explicit protection states: `clear`, `protected`, and `unknown`.

- Clear media may be eligible for download only after the user has authorized access and the adapter grants that action.
- Protected media may be resolved and inspected for non-sensitive metadata, but it is denied before job creation.
- Unknown media is treated as protected for download purposes until a trusted adapter can establish that it is clear.

The application must not add or call code for DRM key extraction, CDM manipulation, license requests intended to obtain keys, license circumvention, stream decryption, or protected-playback bypasses. Browser-assisted login may be used only to establish an authorized session with an adapter. Secrets stay in the operating-system credential store in the implementation phase; they are never written to logs, job payloads, or analytics.

The initial development fixture is clear HLS and is served locally. External services, including Amazon and JioHotstar, are represented only by disabled adapter placeholders until a separate, authorized integration review is complete.

