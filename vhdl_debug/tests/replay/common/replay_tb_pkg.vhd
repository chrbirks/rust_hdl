-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;
use ieee.math_real.all;

library std;
use std.textio.all;

-- Helpers for benches that record inputs and internal probes per clock.
package replay_tb_pkg is
    -- Appends a CSV field.
    procedure field (l : inout line; s : string);
    function bin (v : std_ulogic_vector) return string;
    function bin (v : std_ulogic) return string;
    function bin (v : boolean) return string;
    function bin (v : integer; w : natural) return string;
    -- Random bits; '1' with probability p.
    procedure rand (variable s1, s2 : inout positive; p : real; variable b : out std_logic);
    procedure rand (variable s1, s2 : inout positive; variable v : out std_logic_vector);
end package;

package body replay_tb_pkg is
    procedure field (l : inout line; s : string) is
    begin
        if l /= null and l'length > 0 then
            write(l, string'(","));
        end if;
        write(l, s);
    end procedure;

    function bin (v : std_ulogic_vector) return string is
    begin
        return to_string(v);
    end function;

    function bin (v : std_ulogic) return string is
    begin
        return to_string(v);
    end function;

    function bin (v : boolean) return string is
    begin
        if v then
            return "1";
        end if;
        return "0";
    end function;

    function bin (v : integer; w : natural) return string is
    begin
        if v < 0 then
            return to_string(std_ulogic_vector(to_signed(v, w)));
        end if;
        return to_string(std_ulogic_vector(to_unsigned(v, w)));
    end function;

    procedure rand (variable s1, s2 : inout positive; p : real; variable b : out std_logic) is
        variable x : real;
    begin
        uniform(s1, s2, x);
        if x < p then
            b := '1';
        else
            b := '0';
        end if;
    end procedure;

    procedure rand (variable s1, s2 : inout positive; variable v : out std_logic_vector) is
        variable b : std_logic;
    begin
        for i in v'range loop
            rand(s1, s2, 0.5, b);
            v(i) := b;
        end loop;
    end procedure;
end package body;
