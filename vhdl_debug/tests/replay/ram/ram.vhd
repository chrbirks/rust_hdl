-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

-- Two RAM banks selected by Addr(4), a ROM lookup and a write counter.
entity ram is
    port (
        Clk     : in  std_logic;
        Rst     : in  std_logic;
        Wr      : in  std_logic;
        Addr    : in  std_logic_vector(4 downto 0);
        Wr_Data : in  std_logic_vector(7 downto 0);
        Rd_Data : out std_logic_vector(7 downto 0);
        Code    : out std_logic_vector(3 downto 0);
        Writes  : out std_logic_vector(5 downto 0)
    );
end entity;

architecture rtl of ram is
    type Rom_t is array (0 to 3) of std_logic_vector(3 downto 0);
    constant Rom_c : Rom_t := ("0011", "0101", "1001", "1110");

    type Data_a is array (0 to 1) of std_logic_vector(7 downto 0);
    signal rd_bank : Data_a;
    signal bank_q  : std_logic;
    signal code_r  : std_logic_vector(3 downto 0);
    signal writes_r : unsigned(5 downto 0);
begin
    g_bank : for i in 0 to 1 generate
        signal wr_i : std_logic;
    begin
        wr_i <= Wr when unsigned(Addr(4 downto 4)) = i else '0';
        i_bank : entity work.ram_bank
            port map (
                Clk     => Clk,
                Wr      => wr_i,
                Addr    => Addr(3 downto 0),
                Wr_Data => Wr_Data,
                Rd_Data => rd_bank(i)
            );
    end generate;

    process (Clk) is
    begin
        if rising_edge(Clk) then
            bank_q <= Addr(4);
            code_r <= Rom_c(to_integer(unsigned(Wr_Data(1 downto 0))));
            if Wr = '1' then
                writes_r <= writes_r + 1;
            end if;
            if Rst = '1' then
                writes_r <= (others => '0');
            end if;
        end if;
    end process;

    Rd_Data <= rd_bank(1) when bank_q = '1' else rd_bank(0);
    Code    <= code_r;
    Writes  <= std_logic_vector(writes_r);
end architecture;
