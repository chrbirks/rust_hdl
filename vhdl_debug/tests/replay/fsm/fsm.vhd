-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

library work;
use work.fsm_pkg.all;

-- Sums four valid samples and emits the sum (two-process style).
entity fsm is
    port (
        Clk       : in  std_logic;
        Rst       : in  std_logic;
        In_Valid  : in  std_logic;
        In_Data   : in  std_logic_vector(7 downto 0);
        Out_Ready : in  std_logic;
        Out_Valid : out std_logic;
        Out_Data  : out std_logic_vector(9 downto 0)
    );
end entity;

architecture rtl of fsm is
    signal r, r_next : TwoProcess_r;
begin
    p_comb : process (all) is
        variable v : TwoProcess_r;
    begin
        v := r;
        case r.State is
            when Idle_s =>
                v.Sum := (others => '0');
                v.Cnt := 0;
                if In_Valid = '1' then
                    v.State := Collect_s;
                end if;
            when Collect_s =>
                if In_Valid = '1' then
                    v.Sum  := r.Sum + unsigned(In_Data);
                    v.Last := In_Data;
                    v.Odd  := In_Data(0) = '1';
                    v.Cnt  := r.Cnt + 1;
                    if r.Cnt = 3 then
                        v.State := Emit_s;
                    end if;
                end if;
            when Emit_s =>
                v.Out_V := '1';
                v.State := Wait_s;
            when Wait_s =>
                if Out_Ready = '1' then
                    v.Out_V := '0';
                    v.State := Idle_s;
                end if;
        end case;
        if Rst = '1' then
            v.State := Idle_s;
            v.Out_V := '0';
            v.Cnt   := 0;
            v.Odd   := false;
        end if;
        r_next <= v;
    end process;

    p_seq : process (Clk) is
    begin
        if rising_edge(Clk) then
            r <= r_next;
        end if;
    end process;

    Out_Valid <= r.Out_V;
    Out_Data  <= std_logic_vector(r.Sum);
end architecture;
