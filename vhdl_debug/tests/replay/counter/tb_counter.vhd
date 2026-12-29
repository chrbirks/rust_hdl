-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

library std;
use std.textio.all;

library work;
use work.replay_tb_pkg.all;

-- Random inputs, reset for one clock at ResetAt_g; writes the inputs and
-- the internal signals sampled at each rising edge.
entity tb_counter is
    generic (
        Cycles_g  : positive := 400;
        ResetAt_g : natural  := 50
    );
end entity;

architecture sim of tb_counter is
    signal Clk   : std_logic := '0';
    signal Rst   : std_logic;
    signal En    : std_logic;
    signal Load  : std_logic;
    signal Value : std_logic_vector(7 downto 0);
    signal Count : std_logic_vector(7 downto 0);
    signal Wrap  : std_logic;
    signal done  : boolean := false;
begin
    i_dut : entity work.counter
        port map (Clk, Rst, En, Load, Value, Count, Wrap);

    Clk <= not Clk after 5 ns when not done;

    p_stim : process is
        variable s1 : positive := 7;
        variable s2 : positive := 11;
        variable b  : std_logic;
        variable v  : std_logic_vector(7 downto 0);
    begin
        for t in 0 to Cycles_g - 1 loop
            Rst <= '1' when t = ResetAt_g else '0';
            rand(s1, s2, 0.8, b);
            En <= b;
            rand(s1, s2, 0.03, b);
            Load <= b;
            rand(s1, s2, v);
            Value <= v;
            wait until rising_edge(Clk);
        end loop;
        wait;
    end process;

    p_dump : process is
        alias cnt is <<signal .tb_counter.i_dut.cnt : unsigned(7 downto 0)>>;
        alias wrap_r is <<signal .tb_counter.i_dut.wrap_r : std_logic>>;
        file fi : text open write_mode is "rec/inputs.csv";
        file fp : text open write_mode is "rec/probes.csv";
        variable l : line;
    begin
        write(l, string'("Rst,En,Load,Value"));
        writeline(fi, l);
        write(l, string'("cnt,wrap_r,Count,Wrap"));
        writeline(fp, l);
        for t in 0 to Cycles_g - 1 loop
            wait until rising_edge(Clk);
            field(l, bin(Rst)); field(l, bin(En)); field(l, bin(Load)); field(l, bin(Value));
            writeline(fi, l);
            field(l, bin(std_ulogic_vector(cnt))); field(l, bin(wrap_r));
            field(l, bin(Count)); field(l, bin(Wrap));
            writeline(fp, l);
        end loop;
        done <= true;
        wait;
    end process;
end architecture;
