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

entity tb_ram is
    generic (
        Cycles_g  : positive := 400;
        ResetAt_g : natural  := 20
    );
end entity;

architecture sim of tb_ram is
    signal Clk     : std_logic := '0';
    signal Rst     : std_logic;
    signal Wr      : std_logic;
    signal Addr    : std_logic_vector(4 downto 0);
    signal Wr_Data : std_logic_vector(7 downto 0);
    signal Rd_Data : std_logic_vector(7 downto 0);
    signal Code    : std_logic_vector(3 downto 0);
    signal Writes  : std_logic_vector(5 downto 0);
    signal done    : boolean := false;
begin
    i_dut : entity work.ram
        port map (Clk, Rst, Wr, Addr, Wr_Data, Rd_Data, Code, Writes);

    Clk <= not Clk after 5 ns when not done;

    p_stim : process is
        variable s1 : positive := 13;
        variable s2 : positive := 17;
        variable b  : std_logic;
        variable a  : std_logic_vector(4 downto 0);
        variable v  : std_logic_vector(7 downto 0);
    begin
        for t in 0 to Cycles_g - 1 loop
            Rst <= '1' when t = ResetAt_g else '0';
            rand(s1, s2, 0.5, b);
            Wr <= b;
            rand(s1, s2, a);
            Addr <= a;
            rand(s1, s2, v);
            Wr_Data <= v;
            wait until rising_edge(Clk);
        end loop;
        wait;
    end process;

    p_dump : process is
        alias rd0 is <<signal .tb_ram.i_dut.g_bank(0).i_bank.rd : std_logic_vector(7 downto 0)>>;
        alias rd1 is <<signal .tb_ram.i_dut.g_bank(1).i_bank.rd : std_logic_vector(7 downto 0)>>;
        alias wr1 is <<signal .tb_ram.i_dut.g_bank(1).wr_i : std_logic>>;
        alias bank_q is <<signal .tb_ram.i_dut.bank_q : std_logic>>;
        alias code_r is <<signal .tb_ram.i_dut.code_r : std_logic_vector(3 downto 0)>>;
        alias writes_r is <<signal .tb_ram.i_dut.writes_r : unsigned(5 downto 0)>>;
        file fi : text open write_mode is "rec/inputs.csv";
        file fp : text open write_mode is "rec/probes.csv";
        variable l : line;
    begin
        write(l, string'("Rst,Wr,Addr,Wr_Data"));
        writeline(fi, l);
        write(l, string'("g_bank(0).i_bank.rd,g_bank(1).i_bank.rd,g_bank(1).wr_i,bank_q,code_r,writes_r,Rd_Data,Code,Writes"));
        writeline(fp, l);
        for t in 0 to Cycles_g - 1 loop
            wait until rising_edge(Clk);
            field(l, bin(Rst)); field(l, bin(Wr)); field(l, bin(Addr)); field(l, bin(Wr_Data));
            writeline(fi, l);
            field(l, bin(rd0)); field(l, bin(rd1)); field(l, bin(wr1)); field(l, bin(bank_q));
            field(l, bin(code_r)); field(l, bin(std_ulogic_vector(writes_r)));
            field(l, bin(Rd_Data)); field(l, bin(Code)); field(l, bin(Writes));
            writeline(fp, l);
        end loop;
        done <= true;
        wait;
    end process;
end architecture;
