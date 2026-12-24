# Security policy

hypr-computer lets AI agents see a screen and use a mouse and keyboard, so we take security reports seriously.

## Supported versions

Only the latest release gets security fixes. `hypr-computer update` installs it.

## Reporting a vulnerability

Please **don't open a public issue**. Report it privately through [GitHub's private vulnerability reporting](https://github.com/malik-na/hypr-computer/security/advisories/new).

Include what you can of:

- what an attacker could do, and what they need first (a malicious web page, a prompt-injected agent, local access, …)
- steps to reproduce, or a proof of concept
- the hypr-computer release you're on, and `hyprctl version | head -1`

You'll get an acknowledgement within 3 days and an assessment within 10. Once a fix is released, we'll publish an advisory and credit you, unless you'd rather stay anonymous.

## In scope

Anything that breaks the promises in the [README](README.md#private-and-safe), for example:

- an agent reaching the user's own screen, windows, input or focus instead of its own screen
- getting around `hypr-computer stop`, `allow`, `--sites` or `--read-only`
- an agent seeing or launching a password manager or system password prompt
- network access from the daemon or screen outside the website proxy
- secrets ending up in the action log or daemon output
- the installer or `update` installing something other than a tested release

What an agent's model provider does with the screenshots your agent sends it is outside this project's control.
