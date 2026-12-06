# Simulation, ECS, and Gameplay

## Authority split

`qf-sim` contains deterministic mechanics; `qf-server` owns the match and runs its rules; `qf-client` consumes authoritative snapshots and predicts only the local movement path needed for presentation. There is no client-embedded gametype host.

## Fixed-step simulation

The server advances the simulation at a fixed 125 Hz (8 ms per tick). The `qf-sim` crate owns movement, collision queries, ECS map entities, weapons, damage, pickups, triggers, movers and typed simulation events. It remains usable without a window, GPU or audio device. Public session/protocol values avoid exposing ECS implementation identities.

Deterministic step inputs, stable iteration and seeded randomness are used for repeatable simulation. Hash/replay checks and movement trace fixtures cover core behavior; see [movement and collision](./movement-and-collision.md). Rendering, network timing and audio output are not inputs to the server's simulation state.

## Composing and reading ECS players

- **Bundles describe construction, not eligibility.** A tuple is sufficient for a one-off spawn. Fresh players and partially populated players share a named `PlayerDefaultsBundle`: repair inserts only missing defaults and explicitly replaces the movement state and hitbox. It does not reset a live player's inventory, team or health.
- **Queries describe access; guards check current values.** Weapon systems read health, alive and damageability rather than borrowing them for mutation. A target provides hittable bounds only while alive, damageable and above zero health. Pickups use one collection rule in standalone and ECS play: only an available pickup that actually grants something starts its respawn timer and emits an event. The adapter still owns touch order, visibility and event IDs.
- **Borrow for inspection; own for history.** [`MapEntities::try_player_read`](../qf-sim/src/entities/map_entities/players_api.rs) returns `Ok(None)` for an empty slot and an error for an invalid slot, stale index or incomplete player. The read borrows movement and inventory; roster stats are separate. Match scripts and input checks can inspect live players without cloning them. The simulation copies the same player fields into its committed replication record; a live edit does not rewrite an already-published tick.
- **Stream registered slots.** `iter_player_slots` borrows the sparse index, yields ascending slots and skips gaps or entries whose entity generation or `Slot` no longer matches. It does not require the other player components; checked player reads still diagnose incomplete occupants. `player_slots` collects the same stream for callers that need ownership.
- **Keep actor effects with actors.** Noclip is component presence, while the movement pass still follows the slot index. A reversible match restriction keeps its saved movement statistics on the actor, separately from the simulation-wide hard lock.

## Map entities and spawn filtering

`MapSpawnFilter` supplies the mode tag, team identity, team cap, map pickup switch, map category and teammate-stun policy. A script can select `map_category: "free" | "duel" | "team"` and `teammate_stun: bool` independently of the team cap. When omitted, the old combination is retained: non-team uses free filtering and allows teammate stun; team with cap one uses duel filtering; other team modes use team filtering; team modes suppress teammate stun. Duel filtering still honors both `notduel` and `notfree`, and tag lists retain their existing rules.

The sim applies teammate stun, impulses and self-hit rules at the hit, independently of the script's later health-damage decision. No script is called to choose a physical reaction. The built-in scripts retain their prior policies. The client has its own presentation map projection after content verification.

Inbound target names live only on named map entities; outgoing links remain separate. Live target searches are ASCII-case-insensitive and resolve in lump order, while hashes retain the authored spelling. Delayed-use helpers are unnamed and despawned entities cease matching.

Pickup respawns run before touches, ordered by lump and entity; touches are ordered by player slot and then pickup. Only due respawns and available touch candidates are staged, with availability checked again after another player may have collected an item. Collision is checked before modifying item state; the existing component change ticks are preserved.

The server's `ServerData` does not transmit an arbitrary custom-script spawn filter. For a custom gametype, the client prepares candidate presentation entities from the map, then applies the server's visibility full baseline before drawing and later deltas. Candidates outside the server's visibility index range default hidden. That projection is presentation-only: it does not create client-side simulation entities or assert which entities the script considers gameplay objects.

## Server-side gametype seam

`qf-server::gametype` provides the `GametypeProgram`/`RhaiGametypeHost` seam. The built-in scripts are in `qf-server/scripts/gametypes/`. The script's required hooks define its spawn filter, initialization and tick behavior; optional hooks handle match start, join/leave/team changes, commands, damage, options schema/status, HUD, public objectives and reloads. Mechanics remain in Rust `qf-sim`; the script owns higher-level match/rule decisions.

After queued commands, damage callbacks and the gametype tick, `action_permissions(g,id)` may return `#{can_shoot: bool, can_ready: bool, ready: bool}`. These read-only decisions are sampled once per player before inputs. The match additionally requires a living, playing, non-noclip actor to fire and a playing actor to ready. The same effective values drive human input, bot observations, local-player state and the HUD; a HUD field cannot override the hook. Each serialized `ready` or `toggleready` command separately checks the typed permission at its command boundary; toggling off remains possible when eligibility has ended. The bot's initialization view is sampled at its join boundary. Scripts without this hook retain the legacy adapter: one pre-step HUD sample supplies `can_shoot`, `ready` and warmup/countdown readiness for that player, and is reused for publication.

`select_team(g,id)` is a read-only automatic-team choice: return Alpha `0`, Beta `1`, spectator `2`, or unavailable `-1`. The match invokes it for bots before `on_player_joined` and for `join any` before command dispatch; legacy scripts without it retain the former host tie-break. `g.is_bot(id)` and the existing roster queries let a mode distinguish humans from bots. `g.can_join_team(id,team)` queries the serialized native admission limit, while `g.try_set_team(id,team)` returns whether a change was accepted; the legacy `g.set_team` remains a unit-returning operation but enforces the same limit and rejection feedback. During `init`, `g.set_team_limit(n)` may lower the declared `max_players_in_team` hard limit (0 restores the declared limit; the bounded input range is 0–64). Requests, initial joins and script team writes cannot exceed the effective limit.

`on_roster_changed(g)` lets a mode own readiness when players join, leave or change teams. Bomb uses the roster's human/bot facts to prevent bot-only starts and to unready bots when the last playing human leaves or spectates. An explicit action hook can instead allow bot-only readiness in another mode. Older modes without these hooks retain the host's no-playing-human bot practice behavior and legacy readiness adapter.

`round_reset_epoch(g)` is an optional read-only non-negative integer. The match samples it after initialization and after each gametype tick, even with no recipients; a changed value explicitly resets world sound loops. Loop stops precede new events, and loop starts remain recipient-authorized. A mode without an epoch retains the old Bomb-HUD reset adapter, independently of whether it supplies typed actions; an explicit epoch never resets audio merely because HUD text changes.

`g.standing_bounds(origin)` returns world-space `{mins,maxs}` from the simulation's standing player hull. `g.trace_standing(start,end)` sweeps that same hull against solid world geometry and current movers and returns the usual trace fields. Neither query chooses a spawn or checks other players. Bomb still selects candidates, checks overlap and support, and controls fallback order; it no longer duplicates the standing extents.

Scripts select the reversible restriction with `g.set_movement_restriction(#{ max_speed: 100, dash_speed: 0, jump: false, dash: false, walljump: false })`. The speed is assigned literally and must be an integer in `0..=2000`. The other values are fixed together: the current wire bit masks positive up and special input, so independent action combinations are rejected. `g.set_movement_locked(false)` removes the restriction; the legacy `true` call selects the original 100-speed profile. Dead non-spectators retain the legacy restriction when no profile is selected, while spectators are unrestricted. Effective movement stats and the existing lock bit already reach client prediction; no packet change is needed.

The standalone sim hash includes any actor-owned restriction backup. The match retains its legacy ordered backup encoding, including an empty count; a non-legacy selected speed is additionally hashed. Removing or reusing a slot removes its old actor's backup.

`qf-server --gametype-script PATH` loads a custom server script and advertises its basename as the custom gametype name. This flag belongs to the dedicated server CLI. `qf-client` does not pass a custom script to the managed local server child; run a configured server separately and connect with `--connect`.

### Match-start settings

The engine declares `g_instagib`, `g_knockback_scale`, and `g_self_knockback`. A gametype may add an optional, world-independent `cvar_schema()` containing `{key, type, unit, "default", min, max}` entries. Types are `bool`, `int`, and `float`; booleans omit `min`/`max`. Rhai requires the quoted `"default"` key. Keys are lowercase ASCII identifiers, declarations must be unique, and defaults and inclusive bounds are validated.

The host resolves overrides before world creation and the spawn filter. New scripts can accept `spawn_filter(settings)` to inspect the typed effective map; old `spawn_filter()` scripts remain valid and take precedence if both overloads exist. `g.setting(key)` returns a typed declared value; the legacy, read-only `g.cvar(key)` returns a canonical string and still returns `""` for unknown keys. Legacy Bomb and engine cvar reads remain available to old scripts, but compatibility-only values such as `g_allow_falldamage` are not advertised or overridable knobs. A reload cannot change the frozen declaration or spawn policy.

Use the repeatable dedicated-server flag `--cvar KEY=VALUE`, or `MatchSettings::set` with `ServerMatch::from_bsp_with_settings` / `with_world_and_settings`. Unknown keys, duplicates, non-finite numbers, wrong types and out-of-range values fail startup. Boolean overrides accept `0/1`, `false/true`, `off/on` and `no/yes`. The dedicated `--instagib` and knockback flags remain supported; specifying the same key with `--cvar` is an error. Rust callers can seed the legacy knockback values with `MatchSettings::with_knockback`; explicit settings override those seeds. `ServerMatch::flags()` reports the effective instagib value, and transport takes that bit from the match rather than a stale `ServerData` template. Instagib remains an operator mandate that disables map pickups even when the script requests them.

Bomb owns its declarations, including round/fuse/arm/defuse defaults of 60/30/4/7 seconds. For example, `--cvar g_bomb_roundtime=45` changes the same built-in script to a 45-second round. Bomb also declares carrier preference, spawn protection, score limit, countdown and time limit, with their units and ranges in its script. Settings are frozen per match, not a mutable console or replicated registry.

Hashing retains the old sorted string projection for legacy scripts; typed mode settings additionally include sorted keys, types and effective values. Thus legacy-script hashes remain compatible, while typed Bomb startup hashes change intentionally. Equivalent numeric override spellings resolve to the same hash.

**Pickup interval gate:** Bomb disables map pickups; Freeplay and the current fixtures use the stock item intervals, and none requires category overrides. The G6 gate is therefore not met: no pickup-interval setting or per-tick callback is introduced. The client HUD also currently derives countdowns from the stock item table, so a future mode requiring different intervals must address its presentation contract as well as validated startup policy.

## Bot seam

`qf-server::bot` is separate from the gametype host. `BotProgram` has bounded `init_bot`/`tick_bot` hooks and optional event/reload hooks. Its view contains filtered teammate, enemy, pickup, projectile, HUD and objective data plus trace/line-of-sight queries; staged decisions produce movement, weapon input and commands. The bot does not receive mutable simulation or gametype state. A host error or operation-budget exhaustion discards the staged result and falls back to neutral input.

The match keeps only the latest successfully published bot observations and refreshes them with pre-step HUD and objective data. When no prior observation belongs to a current slot, it skips the bot-specific mover, model and LOS work but still verifies the live carrier against the pre-step HUD. A newly joined bot receives its initial view before its first published observation; a reused slot retains the existing prior-observation behavior. Bot visibility uses strict LOS, independently of wire hull visibility and lookahead.

The server has a built-in practice bot script; `--bots`/`--enemy` request bots and `--bot-script` selects an external bot script. The client does not execute bot code.

## Network replication and client prediction

QFNP snapshots carry local-player state, roster, mover/projectile/dynamic-model updates, gametype HUD values and visibility. Client prediction/reconciliation is local-player movement only; server rules, damage, objective timing and accepted menu commands remain authoritative. Remote models require a present, non-redacted pose. Visibility deltas and mover poses are applied to presentation, not fed back as rule authority.

Replication reads actual ECS players, projectiles, dynamic models, map registry entries and cached mover poses into sorted committed value maps rather than maintaining shadow entities. Commits retain unchanged stamps and infer removals; same-tick live edits wait for the next commit. After tick exhaustion, deltas are unavailable and the baseline falls back to live state. Filtered, despawned or inactive indexed model/mover keys remain represented by false visibility. The mover pose cache refills and sorts its retained buffer; a mid-walk refresh can allocate a replacement while the previous buffer is borrowed, without restoring stale poses.

Match publication reads live projectiles directly rather than building the renderer's complete `SimView` or projectile presentation views. Data-only extraction still requires projectile asset membership and preserves ID ordering; renderer views retain the assets. Its temporary player projections retain roster membership checks, including `PlayerStats`, but copy only publication fields rather than stats or movement event/touch buffers. Inventory is borrowed within the same live publication boundary and frozen in canonical roster rows; recipient-specific disclosure is frozen separately. Committed replication remains a separate input. Directional wire visibility lazily reuses each frozen player's trace-origin validity and clamped-lookahead result within one publication, independently of strict bot LOS. Visibility holds are updated only after the fallible publication reads and hooks succeed.

The transport submits inputs, advances the match and delivers its published output. The match handles damage requests and join feedback; it also decides which events and player fields each recipient may see. A local ECS read does not grant permission to send a player's inventory or position.

Simulation damage requests carry victim, attacker, cause, amount and, when known, weapon attribution. For equal hits in the same tick, the weapon is the first weapon damage fact matching victim, attacker and the exact amount bits, even when later facts name another weapon. Unknown weapons still use the attacker's selected weapon at application time, then the gunblade fallback. The match retains only ordered requests until the existing next-tick damage hook; fall and lava requests also retain the victim's life revision and are rejected after a life change. Feedback reports damage actually applied by the rules.

The separately retained bot event queue is unchanged and remains part of match state. Raw weapon-damage facts are internal and remain forbidden on the wire. Match hashing now uses a distinct internal encoding for those facts (previously hashing one panicked) and a tagged extension for known pending weapons. The legacy hash byte stream is preserved when neither case occurs; hashes are comparison aids within a given contract, not protocol payloads.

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
- Settings are match-start-only; there is no legacy runtime cvar console or replicated cvar registry.

## Current limitations

- Custom spawn filtering is not part of `ServerData`; client candidate filtering is not exact script authority.
- Custom ambient speaker/loop state is not sent as map initialization metadata.
- A client renderer can replace scene state by active spawn generation, but the client network phase does not currently demonstrate a new `ServerData` after activation; live map changes remain unverified.
- Bot behavior is a bounded server-side script interface, not a guarantee of sophisticated navigation or competitive AI.