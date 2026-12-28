# Workstream G integration — exhaustion Up Next refill

The main integrator wired the public handler in `src/routes.rs` beside the existing prepared-Up-Next routes:

```rust
.route(
    "/api/playback-sessions/:session_id/up-next/refill",
    post(up_next::refill_handler),
)
```

No new import is needed: `routes.rs` already imports `post` and `up_next`. `RefillState` implements `FromRef<Arc<AppState>>`, and `tests/up_next_refill.rs::public_handler_accepts_the_integrators_existing_app_state` compile-checks this wiring. No changes are needed in `src/lib.rs`, `src/main.rs`, `templates/base.html`, `Cargo.lock`, or migrations. The service uses the existing prepared run/base-order/candidate/list tables.

Run both refill browser modes after building the binary:

```sh
cargo build --locked
node scripts/player-up-next-refill-browser-test.mjs
UP_NEXT_REFILL_REAL_ROUTE=1 node scripts/player-up-next-refill-browser-test.mjs
```

The default mode injects only refill POST responses so pending, cancellation, malformed-result, and failure behavior can be exercised deterministically. The opt-in real-route mode forwards those POSTs to the actual application handler and verifies the inserted batch in the disposable database. Initial prepared reads, audio, Full Listens, and Recent use the real binary in both modes. The public service and handler are also exercised by `tests/up_next_refill.rs`.
