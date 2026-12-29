-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

package fsm_pkg is
    type State_t is (Idle_s, Collect_s, Emit_s, Wait_s);

    type TwoProcess_r is record
        State : State_t;
        Cnt   : integer range 0 to 5;
        Sum   : unsigned(9 downto 0);
        Last  : std_logic_vector(7 downto 0);
        Odd   : boolean;
        Out_V : std_logic;
    end record;
end package;
