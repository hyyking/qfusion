# Client UI style

The Rust client uses a restrained Warsow-inspired style for menus and connection screens. Gameplay HUD scripts and their chosen fonts are independent of this style.

## Color and typography

| Role | Color |
|---|---|
| Background | `#11151C` |
| Panel | `#1C222C` |
| Primary text | `#F4F6F8` |
| Secondary text | `#AEB9C7` |
| Accent | `#FF9D33` |
| Error | `#FF6B6B` |

Primary, secondary, accent and error text exceed 4.5:1 contrast against the panel. Hover and keyboard focus share an accent edge and changed background, not color alone; pressed controls retain that treatment while activated. Unavailable actions use secondary text and include a reason in their label.

Menu text uses the installed Adem HUD's Droid Sans face. If it cannot be loaded, the client prefers a system sans font (or another usable system font) and displays a warning. If only the bold face is missing, it warns and uses the regular face. A missing usable font is reported rather than silently reverting to the old bitmap menu font.

## Layout and interaction

- Use a small heading/body hierarchy, 8/12/16/24 logical-pixel spacing and 44-pixel rows when the viewport permits.
- Keyboard arrows and Tab move focus; Enter activates, Escape returns, and left/right adjust supported values. Pointer hover and click use the same row geometry.
- Text fields accept typing and IME input and mask passwords. Clipboard shortcuts are not yet available. Lists keep the selected row visible on small windows; the wheel or keyboard can reach additional entries.
- Connection progress represents completed stages, not an estimated time. Download progress is based on the current pack's actual bytes.
- Status, validation and font-fallback problems are visible. A disabled action never pretends that its unavailable backend succeeded.
