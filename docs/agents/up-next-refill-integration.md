# Workstream G integration — exhaustion Up Next refill

The implementation deliberately does not edit the main integrator's shared files. In `src/routes.rs`, add this route beside the existing prepared-Up-Next routes inside `router`:

```rust
.route(
    "/api/playback-sessions/:session_id/up-next/refill",
    post(up_next::refill_handler),
)
```

No new import is needed: `routes.rs` already imports `post` and `up_next`. `RefillState` implements `FromRef<Arc<AppState>>`, and `tests/up_next_refill.rs::public_handler_accepts_the_integrators_existing_app_state` compile-checks this exact wiring.

No changes are needed in `src/lib.rs`, `src/main.rs`, `templates/base.html`, `Cargo.lock`, or migrations. The service uses the existing prepared run/base-order/candidate/list tables. Do not assign a migration for G.

`scripts/player-up-next-refill-browser-test.mjs` intentionally intercepts only the refill POST in its local observing proxy so player behavior can be tested before shared-route integration; initial prepared reads, audio, Full Listens, and Recent use the real binary. The public service and handler are exercised by `tests/up_next_refill.rs`. After adding the route, run the integrated A+G acceptance pass as well; do not treat the proxy suite alone as proof of production route wiring.
