# Program status reports

Programs can report a small status record to their pane with OSC 7501. The pane
keeps up to 256 records, including an optional state, task kind, progress,
application name, title, and message. Reports are untrusted text supplied by
the program running in the pane.

By default, the root program report appears in the pane's status line and in
the activity monitor. The display is refreshed periodically and can be hidden
live with `[mux] program_status_display = false`. Set it to `true` or omit the
key to show reports. Existing activity monitor seat classification continues
to use activity events and process evidence; program reports do not change
whether a seat is working, waiting, idle, stuck, failed, or stopped.

Status text is sanitized before display, and report updates are rate limited.
Reports never drive automation, notifications, mail handling, seat
classification, or process control. Treat the text as a hint, not as verified
information about a program.
