# Opening desktop targets

The Linux input backends resolve `open` through the installed XDG application
registry. Debian needs `python3-gi` for GIO. The client embeds the adapter and
runs it in isolated mode with the target on stdin. It launches an installed
application by desktop ID, asks the session file manager to show an existing
directory, or dispatches a validated HTTP, HTTPS or mail draft URI.

- Guide refuses the command. Dry-run resolves without launching.
- Private mode requires a visible window belonging to the bound process
  instance. Only a unique matching desktop entry can receive a web URL,
  and it must advertise that scheme. Freefall addresses the existing
  D-Bus owner directly through `org.freedesktop.Application.Open` after
  verifying its process ID. A foreground request to open the bound
  application also requires that owner for `Activate`. Browsers without that interface cannot
  receive Private links. Folders and drafts are refused.
  Wrapper scripts and multiple launchers for the same executable can
  prevent verification.
- The last app opened in the task takes precedence if it handles the web
  scheme. Opening a folder clears that choice.
  Plasma controls focus. The adapter cannot identify the frontmost Wayland
  browser. A timeout after five seconds means a handler could still open.

KDE aliases and desktop ID matching adapt
[upstream PR 1916](https://github.com/walidboulanouar/freefall/pull/1916).
[PR 1396](https://github.com/walidboulanouar/freefall/pull/1396) supplied
localized and hidden application test cases. The tests in
`tests/test_linux_opener.py` exercise simulated handlers and isolated GIO
resolution. They do not open a real browser, mail client or Dolphin window.
