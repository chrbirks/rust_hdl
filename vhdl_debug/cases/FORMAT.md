# Case format

A *case* is one failing situation the debugger must explain. The debugger sees
only the case directory. What the true cause is lives elsewhere (see Answers).

## Case directory (visible to the tool)

```
<case-id>/
  case.toml
  ...source files, paths relative to the case directory...
```

`case.toml`:

```toml
id = "proj-0001"            # unique
simulator = "nvc"           # "nvc" or "ghdl"
standard = "2008"           # "93", "2002", "2008", "2019"
description = "free text a user would give: what was seen to fail"  # optional

# Compile order. Every file the testbench needs, framework libraries included.
[[file]]
library = "olo"             # VHDL library name
path = "src/base/vhdl/olo_base_fifo_sync.vhd"
role = "design"             # "design" (candidate for blame), "testbench", "framework"

# Tests. Exactly one has expect = "fail" (the reported failure); the others
# are existing tests of the same design that pass before the fix.
[[test]]
name = "olo_base_fifo_packet_tb.D=4.test_drop"   # unique within the case
library = "olo_tb"
top = "olo_base_fifo_packet_tb"                  # testbench entity
generics = { Depth_g = "4" }                     # strings, passed as -gName=value
vunit = "test_drop"         # VUnit test case name; omit for non-VUnit benches
expect = "fail"             # "fail" or "pass"
timeout_s = 60              # optional wall-clock limit

# Only for replays of a recorded-input capture:
[replay]
top = "olo_base_fifo_packet"     # entity whose inputs were recorded
library = "olo"
generics = { Width_g = "8" }
clock = "Clk"
recording = "rec/inputs.csv"     # see Recording format
reset = "Rst"                    # optional
# What the engineer saw: an output that was wrong at a clock (0-based row
# of the recording) and what it should have been. Values as in the CSV.
symptom = { signal = "Out_Data", cycle = 1234, expected = "10100000" }
# Inputs tied to a constant on the board and therefore not recorded.
constants = { Coef_WrEna = "0" }
# A RAM port reading the word another port writes at the same edge gets
# "x" (unknown, default), "old" or "new" data. Set it to what the RAM
# primitive does; VHDL simulators give old or new by process order.
ram_collisions = "x"
# Registers and RAM words without an initial value in the design start
# "x" (unknown, default) or "zero" (FPGA power-up; not for comparing with
# a simulator run, which starts at 'U').
power_up = "x"
```

A replay case has no `[[file]]` role other than `design` for the replayed
block; its `[[test]]` list may be empty. The recording holds every input
port of `top` (and optionally its outputs, as observed on the board).

### VUnit benches

Copy the VUnit VHDL sources the bench needs into the case (role =
`framework`, library `vunit_lib`). `python run.py --export-json out.json`
gives the compile order. The runner sets `runner_cfg` itself from `vunit`,
with the fixed seed `0123456789abcdef`; do not put it in `generics`.

A VUnit test passes when `vunit_results` in the output path contains
`test_suite_done`. A plain bench passes when the simulator exits 0
(`nvc` default exit severity: error).

### Recording format

CSV, one row per rising edge of `clock`, header = port names, no clock
column. Row t holds the inputs as sampled just before edge t (what the
registers see at that edge); rows start at the first recorded edge, so
without a reset inside the recording the state at row 0 is unknown. Values are
binary strings MSB first, `X` for an unknown bit. A held-back probe file has
the same shape with internal signal names (`u_core.r.cnt`, `g(3).u.s` for a
generate iteration, `mem(2).x` for an array element); enumeration values may
also be written as literals.

`vhdl-debug replay CASE` rebuilds every signal from the recording, see
`vhdl-debug replay --help`.

## Answers (never inside a case directory, never shown to builders)

`answers/<case-id>.toml`:

```toml
kind = "real"               # "real", "seeded", "trap"
project = "neorv32"
source = "commit abc123 / changelog 4.8.1 item 3"   # provenance
replay = false              # true if the case is a recorded-input replay

# Any one of these causes counts as a hit. Each is a place where a change
# alone repairs the behaviour (checked by running it).
[[cause]]
file = "rtl/core/neorv32_cpu_alu.vhd"   # path as in the case directory
lines = [120, 121]                       # 1-based, pre-fix numbering
also = [{ file = "rtl/core/neorv32_cpu.vhd", lines = [88] }]  # same cause elsewhere
all_required = false        # true: the fix needs every place; any one is a hit

# Traps only: the right answer is "not the design".
trap = "testbench"          # "testbench", "generic", "simulator", "recording"

# Extra tests that catch fixes that only silence one check. Files live in
# hidden/<case-id>/, test entries use the [[test]] shape above with
# paths relative to hidden/<case-id>/ and expect = "pass" after a good fix.
hidden_tests = "hidden/<case-id>/hidden.toml"

# Replays only: internal values from the original run, held back from the
# tool, to score how many rebuilt bits match.
probes = "hidden/<case-id>/probes.csv"
```

## Reference runner

`vhdl_debug/cases/run_case.py <case-dir> [--test NAME] [--overlay DIR]`
compiles and runs tests exactly as the debugger does, printing
`PASS`/`FAIL` per test. `--overlay DIR` puts files from DIR over the case
(used to try a fix or add hidden tests).
