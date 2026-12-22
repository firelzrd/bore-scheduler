# borestat

Watch the burst scores of the [BORE](https://github.com/firelzrd/bore-scheduler) CPU scheduler in the terminal.

    sudo borestat            effective nice, -20 to 26
    sudo borestat --score    burst score, 0 to 39

Effective nice is nice plus burst score, the priority the scheduler works with.
The `n` key switches between the two.

It reads `/proc/bore` where the kernel has it, and the scheduler's debug file
otherwise. The debug file has no burst times, so those stay empty.

A row of history is added every 200 ms (`-i`). With `/proc/bore` the newest
line can be updated more often than that, for example every 50 ms with
`-l 0.05`. The debug file is read only once a row, as it is much more costly to
read.

## Download

A statically linked x86-64 program is on the
[releases page](https://github.com/firelzrd/bore-scheduler/releases).

## Building

    cargo build --release

For a program that runs on any distribution:

    RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-unknown-linux-gnu
