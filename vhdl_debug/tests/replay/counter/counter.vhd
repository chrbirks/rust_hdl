-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this file,
-- You can obtain one at http://mozilla.org/MPL/2.0/.
--
-- Copyright (c) 2026, chrbirks

library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity counter is
    generic (
        Width_g : positive := 8
    );
    port (
        Clk   : in  std_logic;
        Rst   : in  std_logic;
        En    : in  std_logic;
        Load  : in  std_logic;
        Value : in  std_logic_vector(Width_g - 1 downto 0);
        Count : out std_logic_vector(Width_g - 1 downto 0);
        Wrap  : out std_logic
    );
end entity;

architecture rtl of counter is
    signal cnt  : unsigned(Width_g - 1 downto 0);
    signal wrap_r : std_logic;
begin
    process (Clk) is
    begin
        if rising_edge(Clk) then
            wrap_r <= '0';
            if Load = '1' then
                cnt <= unsigned(Value);
            elsif En = '1' then
                cnt <= cnt + 1;
                if cnt = 2 ** Width_g - 1 then
                    wrap_r <= '1';
                end if;
            end if;
            if Rst = '1' then
                cnt    <= (others => '0');
                wrap_r <= '0';
            end if;
        end if;
    end process;

    Count <= std_logic_vector(cnt);
    Wrap  <= wrap_r;
end architecture;
