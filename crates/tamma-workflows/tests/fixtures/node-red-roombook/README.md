Trimmed from a real `node --test` (Node 22+, spec reporter) red run of the roombook benchmark
project (v0.1.42, task roombook-move), with host paths replaced by `/work`. Red added tests whose
titles include one built from a template literal in a loop, so Node reports
`ac20_old_data_file_still_works (array file)` and `... ({bookings} file)` for the one declared
title `` `ac20_old_data_file_still_works (${shape} file)` ``.

- `before.txt`: the run before red (the old tests, all passing).
- `after.txt`: red's run (old tests pass, every new test fails).
- `added.js`: the lines red added to the test files.
