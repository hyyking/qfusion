# Networking and QFNP v7

## Implemented topology

`qf-protocol` is the bounded Sans-I/O contract; `qf-server` owns UDP sockets and authoritative match execution; `qf-client` owns a nonblocking UDP socket and a `NetworkSession`. Local play starts a `qf-server` child on loopback. `qf-client --connect HOST:PORT` connects to an already-running server. Both paths use the same handshake and activation flow; the client never embeds the server host.

The protocol is new and custom; it is not compatible with legacy Qfusion/Warsow packets.

## Timing and state

- **Simulation:** fixed 125 Hz (8 ms) in the server.
- **Snapshots:** default 125 Hz, independently configured by `qf-server --snapshot-hz` (valid 1–125 Hz).
- **Commands:** bounded batches of up to four user commands with sequence acknowledgement and retransmission/redundancy support in the session driver.
- **Snapshots:** full baselines and acknowledged-baseline deltas carry local-player state, roster, movers, projectiles, dynamic models, gametype HUD values and visibility. Missing-baseline recovery requests a full snapshot.
- **Presentation:** the client predicts local movement and reconciles acknowledgements; remote poses are interpolated. A roster entry with no pose is explicitly non-renderable, not an origin position.
- **Roster visual state:** an authorized `PlayerRosterPose` carries visual-only `held_weapon: Option<WeaponId>`, `weapon_phase: Option<WeaponState>` (`Ready`, `Firing`, `Reloading`, `SwitchingUp`, `SwitchingDown`), and `crouch: bool`. `crouch` is true only for an exact crouched collision-bound match; transition bounds are not treated as fully crouched. Enemy inventories remain absent; a visible pose never regains its inventory for privacy reasons.
- **Presentation clock:** `SessionSnapshot.presentation_time` carries the displayed fixed `tick`, its fractional position and the newer `source_tick`; it is presentation metadata, not a teleport or inventory reveal.

Each successful match step commits one immutable publication, shared with transport and retained in the match's 257-frame history. The match freezes local state, HUD and visible projectiles, and keeps one roster with independent per-recipient pose, inventory and carrier disclosures. Snapshot assembly compares only the recipient's authorized current and baseline views; it never reconstructs an old baseline from live ECS. A baseline predating a recipient contributes no local or HUD comparison and empty roster/projectile views. Current local, roster and projectile views are required; a current HUD may legitimately be absent.

The transport keeps the current publication handle, acknowledgments and any reliable-transfer or pinned-baseline handles rather than a second owned frame history. Bot observations are retained separately only for the latest successful publication. `ServerMatch::step` returns the committed handle; `tick` and `frame` remain compatibility APIs, with `frame` materializing owned roster views and preserving replication-delta behavior.

## QFNP v7 wire envelope

The protocol constants in `qf-protocol/src/types.rs` are authoritative:

| Property | Value |
|---|---:|
| Magic / version | `QFNP` / 5 |
| Header | 28 bytes |
| Maximum UDP datagram | 1,200 bytes including header |
| Maximum payload | 1,172 bytes |
| User-command batch | 1–4 commands |
| Ordinary snapshot fragments | At most 4 datagrams |
| Uncompressed snapshot body | At most 65,536 bytes |
| Reliable snapshot part data | At most 800 bytes per message |
| Reliable message | At most 65,536 bytes |

## Compatibility boundary

QFNP v7 adds per-weapon refire timers to inventory snapshots and is not compatible with v2/v3/v4/v5/v6 session payloads. Datagram headers outside version 7 are rejected before body decoding. The server retains a bounded, non-amplifying Hello rejection path for the stable v2/v3/v4 Hello envelope, so structurally valid older clients receive a version-mismatch `ConnectRejected` datagram without the server decoding legacy session bodies.

Encoded snapshots fitting the ordinary four-fragment path retain packet-ACK baseline tracking. Larger full snapshots and deltas use ordered reliable parts, with at most eight reliable messages pending before more parts are admitted. The receiver validates and assembles one bounded transfer, applies the complete snapshot, then acknowledges its transfer ID, spawn generation and tick. The server pins that recipient's baseline until a newer base is acknowledged, allowing catch-up beyond the normal 256-tick history window. A delta that cannot fit the 65,536-byte body limit falls back to a full snapshot; if the full snapshot also exceeds the limit, the server reports `SnapshotTooLarge` and disconnects only that peer.

There is no additional total transfer deadline. Existing session idle timeouts still apply; a peer exchanging valid traffic without completing a transfer can remain pending indefinitely, with one bounded transfer and pinned baseline per peer. Reliable parts share the ordered channel with control and event messages, so loss or backpressure can delay them.

Integers and floating-point bit patterns use big-endian wire order. Decoders reject unknown tags, invalid UTF-8, trailing bytes, malformed lengths and invalid values. The crate provides codecs and deterministic session logic, not sockets or cryptographic authentication.

Reliable messages include server/map/content metadata and gametype option schema, option status, server prints and typed gameplay events. Weapon-combo awards are recipient-scoped (`NetGameEvent::Award`) and include classifications such as RL-to-EB. A remote positive-damage marker is carried as `NetGameEvent::Pain { actor, origin }`; it has no damage amount or inventory and uses the same actor visibility policy as Pmove. Snapshot state is bounded and may use a `CMP1`-qualified delta-body encoding. Entity visibility is a full bitset on a full snapshot and an indexed change list on deltas; visibility indices not included by the server are not implicitly visible.

## Server and client commands

The server requires `<MAP>` (raw BSP or PK3). Key options include `--bind` (default `0.0.0.0:27960`), `--entry`, repeatable `--game-dir`, `--gametype bomb|freeplay`, `--gametype-script`, `--bots 0..63`, `--enemy`, `--bot-script`, `--max-clients 1..64`, `--snapshot-hz 1..125`, `--password`, `--pure`, `--no-pure`, `--cheats`, `--instagib`, `--g-knockback-scale`, `--g-self-knockback`, repeatable `--cvar KEY=VALUE`, `--http-bind`, `--no-http-content`, `--content-base-url`, `--exit-on-disconnect`, `--idle-timeout-ms`, `--start-match`, `--trace` and `--trace-ticks`.

A PK3 map is pure by default unless `--no-pure` is selected; `--pure` requires a PK3 input. In pure mode the server advertises the allowed pack set as required and constrains its VFS to that set. `--no-pure` does not mean “no map verification”: the selected map pack and map bytes are still checked by the client.

Example dedicated server (built-in HTTP serving remains enabled):

```powershell
qf-server.exe 'C:\Warsow\basewsw\map_wbomb1.pk3' --game-dir 'C:\Warsow\basewsw' --bind 0.0.0.0:27960 --pure
```

Then connect a client from another terminal:

```powershell
qf-client.exe --connect 127.0.0.1:27960 --name Ada --game-dir 'C:\Warsow\basewsw'
```

`qf-server --help` and `qf-swarm --help` are the CLI authority. `qf-client` opens its main menu without a target, or accepts one positional map or `--connect`; screenshots require a target. Its generated `--help` includes `--name`, `--password`, `--no-downloads`, `--team`, repeatable `--game-dir`, `--hud`, `--screenshot` and rendering/profiling flags. The executable parser is in `qf-client/src/cli.rs`.

## HTTP content and pure VFS

When the server has distributable PK3s, it starts its built-in HTTP content service unless `--no-http-content` is set. `--http-bind` selects its bind address (otherwise the UDP bind IP with an ephemeral port). The server binds each transfer to an active session and serves only indexed archives; `--content-base-url` advertises an external HTTP mirror instead of starting the built-in listener.

The client accepts only safe `.pk3` manifest entries, checks file size and SHA-256, mounts verified packs, then verifies map name/entry and BSP SHA-256 before `Begin`. Downloads use the managed Qfusion cache; `--no-downloads` turns a missing required pack into a connection failure. Pure VFS lookup is limited to the server's allowed archive digests, so loose/unapproved overrides do not replace verified pure content.

## Gametype options and bot seam

`qf-protocol` carries `GametypeOptionDef` schemas (`Toggle`, `SingleSelect`, `MultiSelect`) and authoritative option values. Menus issue a `SetOption` command; displayed values update from server status rather than optimistic client state. A custom gametype's wire identity is its script-derived name, and its behavior remains server-authoritative.

`--gametype-script` and `--bot-script` configure separate server-side sandbox hosts. The client CLI can request built-in local Bomb/Freeplay and bots, but it does not supply a custom script to the managed child. Run a separately configured `qf-server` for custom scripts, then connect with `--connect`.

`--cvar g_bomb_roundtime=45` is a validated match-start override, not a runtime console command or a replicated registry. Engine and mode declarations, validation, legacy reads and map policy are described in [simulation and gameplay](./simulation-and-gameplay.md#match-start-settings). The effective instagib flag is still published in `ServerData`.

## Verification commands

Use an isolated `CARGO_TARGET_DIR` and run Cargo commands serially when sharing a target directory:

```powershell
cargo test --locked -p qf-protocol
cargo test --locked -p qf-server --test virtual_net --test live_udp --test http_content --test snapshot_consistency --test gametype_host --test gametype_sandbox --test bot_seam
cargo test --locked -p qf-client
```

No latency-compensation, Internet-scale impairment, discovery, account or matchmaking guarantee is implied by these tests.