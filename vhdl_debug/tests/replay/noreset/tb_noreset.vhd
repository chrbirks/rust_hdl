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

entity tb_noreset is
    generic (
        Cycles_g : positive := 200
    );
end entity;

architecture sim of tb_noreset is
    signal Clk   : std_logic := '0';
    signal Din   : std_logic;
    signal Add   : std_logic_vector(3 downto 0);
    signal Shift : std_logic_vector(5 downto 0);
    signal Acc   : std_logic_vector(7 downto 0);
    signal Tick  : std_logic;
    signal done  : boolean := false;
begin
    i_dut : entity work.noreset
        port map (Clk, Din, Add, Shift, Acc, Tick);

    Clk <= not Clk after 5 ns when not done;

    p_stim : process is
        variable s1 : positive := 21;
        variable s2 : positive := 23;
        variable b  : std_logic;
        variable v  : std_logic_vector(3 downto 0);
    begin
        for t in 0 to Cycles_g - 1 loop
            rand(s1, s2, 0.5, b);
            Din <= b;
            rand(s1, s2, v);
            Add <= v;
            wait until rising_edge(Clk);
        end loop;
        wait;
    end process;

    p_dump : process is
        alias sr is <<signal .tb_noreset.i_dut.sr : std_logic_vector(5 downto 0)>>;
        alias acc_r is <<signal .tb_noreset.i_dut.acc_r : unsigned(7 downto 0)>>;
        alias tick_r is <<signal .tb_noreset.i_dut.tick_r : std_logic_vector(2 downto 0)>>;
        alias parity is <<signal .tb_noreset.i_dut.parity : std_logic>>;
        file fi : text open write_mode is "rec/inputs.csv";
        file fp : text open write_mode is "rec/probes.csv";
        variable l : line;
    begin
        write(l, string'("Din,Add"));
        writeline(fi, l);
        write(l, string'("sr,acc_r,tick_r,parity,Tick"));
        writeline(fp, l);
        for t in 0 to Cycles_g - 1 loop
            wait until rising_edge(Clk);
            field(l, bin(Din)); field(l, bin(Add));
            writeline(fi, l);
            field(l, bin(sr)); field(l, bin(std_ulogic_vector(acc_r)));
            field(l, bin(tick_r)); field(l, bin(parity)); field(l, bin(Tick));
            writeline(fp, l);
        end loop;
        done <= true;
        wait;
    end process;
end architecture;
