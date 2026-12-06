# Menu and UI Surface Inventory

This inventory separates the legacy base-client reference from the Rust client's supported flows. The Rust UI uses its own minimal style rather than reproducing the C++ QML screens.

## Base C/C++ reference surfaces

The original client exposes online server discovery/direct connect, a local-game gametype/map/rules wizard, demos, settings, quit/disconnect, and a connected in-game stack for joining, teams, readiness, loadout and match actions. Its QML pages remain useful UX references, but they are not Rust implementations.

## Rust surfaces currently implemented

| Surface | Current behavior |
|---|---|
| Main menu | No-target startup offers local play, direct connect, settings and quit. Unsupported entries are marked unavailable. |
| Local game | Choose Bomb or Freeplay, a discovered BSP/PK3 map and a bot count. A content directory can be entered and rescanned. |
| Online | Direct connection to a QFNP server, with nickname, optional password and download control. Server discovery is unavailable. |
| Connection/status | Labeled startup stages and per-pack HTTP progress; cancellation and dismissed errors return to the menu. |
| In-game lobby/pause | Opened after activation for spectators; provides active session actions such as join/team, ready state, options and resume/back routes. |
| Team selection | Requests Alpha, Beta, Any Team or Spectate through a command; accepted state comes from the server. |
| Gametype options | Constructed from the server-provided schema. No schema means no options row. |
| Sound settings | Master-volume slider with pointer dragging and left/right keyboard adjustment; the setting is saved locally. |
| HUD | Scripted gameplay HUDs and their settings remain available. The separate Legacy Layout editor has been removed. |
| Screenshot | Headless world-only mode for local map input without `--hud`; network-backed projection for HUD/local-server or remote screenshots. |

`M` opens team/lobby, `L` opens options, and Escape opens or returns from menus or cancels a connection. Keyboard and pointer navigation route to UI actions, not direct simulation mutations. See the [style guide](./ui-style-guide.md).

HUD settings require an active game. Fullscreen, field of view and sensitivity changes apply to the current client run; audio and HUD settings retain their existing local persistence.

## Schema-driven options

`qf-protocol::GametypeOptionDef` provides an option id, label, command, kind and choices. The client:

- draws `Toggle` options inline and sends the schema command with arguments;
- draws `SingleSelect` choices in a paged submenu;
- supports bounded `MultiSelect { count: 2 }` pair menus;
- refreshes markers from server-authoritative `OptionsStatus`, not optimistic local state;
- filters invalid/empty definitions and returns to a safe root page if an option is no longer present.

This supports built-in and custom server-defined options without hard-coding Bomb-specific choices. It is not a general server-authored arbitrary screen/layout language.

## Not ported / not claimed

The Rust client does not implement server discovery, matchmaking/accounts, update/intro gates, demo playback, chat, callvotes or the full legacy settings wizard. The local wizard supports the existing built-in gametypes and bot count, not the legacy public-LAN and bot-skill controls. A positional map is a local server launch, not a local simulation mode. See [launch UX](./launch-to-game-ux.md) and [Bomb UX](./bomb-match-ux.md).