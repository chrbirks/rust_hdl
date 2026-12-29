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
use work.fsm_pkg.all;

entity tb_fsm is
    generic (
        Cycles_g  : positive := 400;
        ResetAt_g : natural  := 30
    );
end entity;

architecture sim of tb_fsm is
    signal Clk       : std_logic := '0';
    signal Rst       : std_logic;
    signal In_Valid  : std_logic;
    signal In_Data   : std_logic_vector(7 downto 0);
    signal Out_Ready : std_logic;
    signal Out_Valid : std_logic;
    signal Out_Data  : std_logic_vector(9 downto 0);
    signal done      : boolean := false;
begin
    i_dut : entity work.fsm
        port map (Clk, Rst, In_Valid, In_Data, Out_Ready, Out_Valid, Out_Data);

    Clk <= not Clk after 5 ns when not done;

    p_stim : process is
        variable s1 : positive := 3;
        variable s2 : positive := 5;
        variable b  : std_logic;
        variable v  : std_logic_vector(7 downto 0);
    begin
        for t in 0 to Cycles_g - 1 loop
            Rst <= '1' when t = ResetAt_g else '0';
            rand(s1, s2, 0.4, b);
            In_Valid <= b;
            rand(s1, s2, v);
            In_Data <= v;
            rand(s1, s2, 0.5, b);
            Out_Ready <= b;
            wait until rising_edge(Clk);
        end loop;
        wait;
    end process;

    p_dump : process is
        alias r is <<signal .tb_fsm.i_dut.r : TwoProcess_r>>;
        alias rn is <<signal .tb_fsm.i_dut.r_next : TwoProcess_r>>;
        file fi : text open write_mode is "rec/inputs.csv";
        file fp : text open write_mode is "rec/probes.csv";
        variable l : line;
    begin
        write(l, string'("Rst,In_Valid,In_Data,Out_Ready"));
        writeline(fi, l);
        write(l, string'("r.state,r.cnt,r.sum,r.last,r.odd,r.out_v,r_next.state,r_next.sum,Out_Valid,Out_Data"));
        writeline(fp, l);
        for t in 0 to Cycles_g - 1 loop
            wait until rising_edge(Clk);
            field(l, bin(Rst)); field(l, bin(In_Valid)); field(l, bin(In_Data)); field(l, bin(Out_Ready));
            writeline(fi, l);
            field(l, State_t'image(r.State)); field(l, bin(r.Cnt, 3));
            field(l, bin(std_ulogic_vector(r.Sum))); field(l, bin(r.Last));
            field(l, bin(r.Odd)); field(l, bin(r.Out_V));
            field(l, State_t'image(rn.State)); field(l, bin(std_ulogic_vector(rn.Sum)));
            field(l, bin(Out_Valid)); field(l, bin(Out_Data));
            writeline(fp, l);
        end loop;
        done <= true;
        wait;
    end process;
end architecture;
