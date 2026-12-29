-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

library work;
use work.ram_pkg.all;

-- 16x8 RAM, registered read, no reset (contents unknown until written).
entity ram_bank is
    port (
        Clk     : in  std_logic;
        Wr      : in  std_logic;
        Addr    : in  std_logic_vector(3 downto 0);
        Wr_Data : in  std_logic_vector(7 downto 0);
        Rd_Data : out std_logic_vector(7 downto 0)
    );
end entity;

architecture rtl of ram_bank is
    signal mem : Mem_t;
    signal rd  : std_logic_vector(7 downto 0);
begin
    process (Clk) is
    begin
        if rising_edge(Clk) then
            if Wr = '1' then
                mem(to_integer(unsigned(Addr))) <= Wr_Data;
            end if;
            rd <= mem(to_integer(unsigned(Addr)));
        end if;
    end process;

    Rd_Data <= rd;
end architecture;
