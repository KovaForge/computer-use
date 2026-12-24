# Accessibility

hypr-computer should be usable by everyone who runs Hyprland, including people who use a keyboard only, a screen reader, magnification or high-contrast themes.

## What we aim for

- **Everything works from the terminal.** Every action — watching, stopping, limiting and reviewing agents — is a `hypr-computer` command with plain-text output, so it works with screen readers and braille displays.
- **Keyboard first.** The live view opens with Super+0 and hands control back with Escape twice. No feature needs a mouse.
- **Notices are standard notifications.** The "agent is working" notice goes through your desktop's notification service, so it follows your theme, font size and any reader that announces notifications.
- **Docs are plain Markdown** with real headings, tables and descriptive link text.
- **Messages say what to do.** Errors and `hypr-computer check` results (PASS, WARN, FAIL) are words, not only colour or symbols, and each failure names its fix.

## Known limitations

- The live view of the agent's screen is a picture of another screen. Its contents aren't exposed to screen readers; use `hypr-computer log <agent>` to follow what an agent did in text.
- Only Hyprland is supported, so assistive tools that need another desktop can't be used alongside it yet.

## Reporting a barrier

If something gets in your way, [open an issue](https://github.com/malik-na/hypr-computer/issues/new?template=accessibility.yml) with the accessibility template, or, if you'd rather not post publicly, open a [private report](https://github.com/malik-na/hypr-computer/security/advisories/new) and start its title with "Accessibility:". Accessibility bugs are treated as bugs, not feature requests.
