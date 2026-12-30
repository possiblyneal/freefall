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
  D-Bus owner directly after checking its PID and process start time.
  Freefall inspects the owner's interfaces before sending the URL. It
  prefers `org.freedesktop.Application.Open` and also supports
  `org.gtk.Application.Open` with an empty hint. A foreground request to
  open the bound application still requires the freedesktop `Activate`
  method. Wayland Private Background rechecks its single accessible
  window before dispatch and never requests app activation.
  Wrapper scripts, duplicate launchers and unsupported interfaces
  can prevent verification. Private links never go to a substitute
  handler. Folders and drafts are refused.
- For ordinary web links, Freefall prefers the last app opened in the
  task if it handles the scheme. Opening a folder clears that choice.
  Otherwise Freefall checks the front window on the shared Plasma display.
  Its process must match a single visible compatible launcher by executable.
  Freefall checks the PID and start time again before launch. Without a
  verified match, it uses the desktop default. Plasma controls focus.
- A failed dispatch never triggers a second launch. After a five-second
  timeout a handler could still open.

KDE aliases and desktop ID matching adapt
[upstream PR 1916](https://github.com/walidboulanouar/freefall/pull/1916).
[PR 1396](https://github.com/walidboulanouar/freefall/pull/1396) supplied
localized and hidden application test cases. The tests in
`tests/test_linux_opener.py` exercise simulated handlers and isolated GIO
resolution. They do not open a real browser, mail client or Dolphin window.
