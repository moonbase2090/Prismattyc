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

## The terminal pmux runs in

An attached client passes the root report of the pane it shows on to its own
terminal, as `OSC 7501 ; state=... ST` with the kind of a block and the
progress when the program gave them:

```text
OSC 7501 ; state=working:progress=40 BEL
OSC 7501 ; state=blocked:kind=question BEL
OSC 7501 ; state=clear BEL
```

A terminal that marks its tabs can use this to show that a pmux tab is working
or waiting. A terminal that does not know the code ignores it.

Only those three fields go out, each from a fixed set of values, so no text a
program wrote reaches the outer terminal this way. Only a changed report is
sent: a switch to a pane whose report is the same sends nothing. The report
is `state=clear` when the pane has none or the client detaches. While
`program_status_display` is `false` the pane has no report to pass on. The
update rate is the display's.
