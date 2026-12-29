-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

-- No reset: the shift register becomes known as inputs shift in, the
-- accumulator never does, the register with an initial value is known
-- from the start.
entity noreset is
    port (
        Clk   : in  std_logic;
        Din   : in  std_logic;
        Add   : in  std_logic_vector(3 downto 0);
        Shift : out std_logic_vector(5 downto 0);
        Acc   : out std_logic_vector(7 downto 0);
        Tick  : out std_logic
    );
end entity;

architecture rtl of noreset is
    signal sr     : std_logic_vector(5 downto 0);
    signal acc_r  : unsigned(7 downto 0);
    signal tick_r : std_logic_vector(2 downto 0) := "001";
    signal parity : std_logic;
begin
    process (Clk) is
    begin
        if rising_edge(Clk) then
            sr     <= sr(4 downto 0) & Din;
            acc_r  <= acc_r + unsigned(Add);
            tick_r <= tick_r(1 downto 0) & tick_r(2);
            parity <= sr(5) xor sr(0);
        end if;
    end process;

    Shift <= sr;
    Acc   <= std_logic_vector(acc_r);
    Tick  <= tick_r(2) and parity;
end architecture;
