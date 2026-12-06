# Simulation, ECS, and Gameplay

## Authority split

`qf-sim` contains deterministic mechanics; `qf-server` owns the match and runs its rules; `qf-client` consumes authoritative snapshots and predicts only the local movement path needed for presentation. There is no client-embedded gametype host.

## Fixed-step simulation

The server advances the simulation at a fixed 125 Hz (8 ms per tick). The `qf-sim` crate owns movement, collision queries, ECS map entities, weapons, damage, pickups, triggers, movers and typed simulation events. It remains usable without a window, GPU or audio device. Public session/protocol values avoid exposing ECS implementation identities.

Deterministic step inputs, stable iteration and seeded randomness are used for repeatable simulation. Hash/replay checks and movement trace fixtures cover core behavior; see [movement and collision](./movement-and-collision.md). Rendering, network timing and audio output are not inputs to the server's simulation state.

## Map entities and spawn filtering

`MapSpawnFilter` is a generic map-entity selection policy used by `MapEntities::spawn_with_filter`. Its team-based flag also controls whether friendly hits cause stun. The built-in server scripts provide the policy for Bomb and Freeplay. The client has its own presentation map projection after content verification.

The server's `ServerData` does not transmit an arbitrary custom-script spawn filter. For a custom gametype, the client prepares candidate presentation entities from the map, then applies the server's visibility full baseline before drawing and later deltas. Candidates outside the server's visibility index range default hidden. That projection is presentation-only: it does not create client-side simulation entities or assert which entities the script considers gameplay objects.

## Server-side gametype seam

`qf-server::gametype` provides the `GametypeProgram`/`RhaiGametypeHost` seam. The built-in scripts are in `qf-server/scripts/gametypes/`. The script's required hooks define its spawn filter, initialization and tick behavior; optional hooks handle match start, join/leave/team changes, commands, damage, options schema/status, HUD, public objectives and reloads. Mechanics remain in Rust `qf-sim`; the script owns higher-level match/rule decisions.

`qf-server --gametype-script PATH` loads a custom server script and advertises its basename as the custom gametype name. This flag belongs to the dedicated server CLI. `qf-client` does not pass a custom script to the managed local server child; run a configured server separately and connect with `--connect`.

## Bot seam

`qf-server::bot` is separate from the gametype host. `BotProgram` has bounded `init_bot`/`tick_bot` hooks and optional event/reload hooks. Its view contains filtered teammate, enemy, pickup, projectile, HUD and objective data plus trace/line-of-sight queries; staged decisions produce movement, weapon input and commands. The bot does not receive mutable simulation or gametype state. A host error or operation-budget exhaustion discards the staged result and falls back to neutral input.

The server has a built-in practice bot script; `--bots`/`--enemy` request bots and `--bot-script` selects an external bot script. The client does not execute bot code.

## Network replication and client prediction

QFNP snapshots carry local-player state, roster, mover/projectile/dynamic-model updates, gametype HUD values and visibility. Client prediction/reconciliation is local-player movement only; server rules, damage, objective timing and accepted menu commands remain authoritative. Remote models require a present, non-redacted pose. Visibility deltas and mover poses are applied to presentation, not fed back as rule authority.

Server gameplay events include typed weapon, trigger, pickup, sound, explosion, kill-feed and announcement data. This supports replicated sound events, but not every ambient loop can be reconstructed from snapshots. In particular custom server metadata omits ambient speaker initialization; no custom ambient authority is claimed.

## Gameplay parity

- `qf-server --instagib` gives players in built-in Bomb and Freeplay an instagun with unlimited ammunition and lethal weapon damage. Normal loadout options and map pickups are disabled.
- Fall events and lava immersion cause authoritative damage; fall-damage exclusions such as jump pads and no-damage surfaces still apply.
- Weapon hits apply knockback and stun timers as well as velocity, including the distinctions for self, teammate and soft-knockback hits. Splash knockback uses legacy capsule falloff, vertical push bias and default weapon-jump scaling; low projectile hits on grounded players push upward, spread weapons push along the aim direction, and electrobolt knockback falls off with distance.
- Projectile splash damage and stun use legacy capsule falloff. Five visibility traces and a bounded wave-front allow splash to reach players around obstacles.
- `qf-server --g-knockback-scale VALUE` and `--g-self-knockback VALUE` configure global and eligible self-splash knockback at startup (defaults `1.0` and `1.18`). Values must be finite; non-positive values suppress the corresponding push. Gametype scripts can read the values with `g.cvar`.
- Shockwave projectiles apply their legacy-default corona damage, stun and knockback after the flight grace period, subject to range and world obstruction.
- Bomb players joining during the pre-round can participate in that round, spawn locations avoid occupied player bounds, and a full team rejects join requests. If no safe spawn can be found, the player remains ghosted and the server emits `spawn_failed`.

## Known legacy behavior differences

The legacy C++ engine and its AngelScript gametypes are the behavioral reference, but the Rust server is not yet a complete port. The [Rust Bomb rules](../qf-server/scripts/gametypes/bomb.rhai) can be compared with the [legacy Bomb rules](../../source/server/game/progs/gametypes/bomb/main.as). In particular:

- Weapon traces use current server hitboxes; legacy anti-lag traces against collision history.
- Splash propagation covers players against world geometry and solid movers; legacy also considers damageable non-player entities and volatile projectiles. Rust intentionally fixes the legacy fallback's zero-mask bug so the wave can propagate around obstacles.
- The knockback cvars are startup settings, not runtime console variables. The shockwave corona uses the legacy default `g_shockwave_fly_*` scales, which are not configurable.
- Slime and drowning do not yet cause the legacy world-effect damage. Instagun wall impacts apply knockback, but the legacy `g_instajump` toggle is not exposed.
- World-death kill-feed entries still use the existing gunblade fallback; the event does not encode falling or lava as a cause.
- Bomb can start with only one team ready and does not abort when a team becomes empty. After a match reaches postmatch, the built-in script does not restart or rotate the map.
- During Bomb spawn protection, Rust damages the attacker but not the teammate. The legacy server also damages the teammate when team damage is enabled.
- A Bomb site explosion activates indexed explosive targets, not arbitrary linked map targets. The legacy site activates its full target chain.
- A planter's departure or death during the placement animation drops the bomb in Rust; legacy leaves the placed bomb in place.
- Bomb loadout preferences are keyed by slot and persist after disconnect; the legacy gametype creates fresh preferences for a newly connected player.
- Built-in Bomb cvar values are server defaults rather than the legacy server's configurable cvars. A custom gametype script can define different rules.

## Current limitations

- Custom spawn filtering is not part of `ServerData`; client candidate filtering is not exact script authority.
- Custom ambient speaker/loop state is not sent as map initialization metadata.
- A client renderer can replace scene state by active spawn generation, but the client network phase does not currently demonstrate a new `ServerData` after activation; live map changes remain unverified.
- Bot behavior is a bounded server-side script interface, not a guarantee of sophisticated navigation or competitive AI.