library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity sub is port (clk : in std_logic; q : out unsigned(7 downto 0)); end;
architecture a of sub is
  signal cnt : unsigned(7 downto 0) := (others => '0');
begin
  process (clk) begin if rising_edge(clk) then cnt <= cnt + 1; end if; end process;
  q <= cnt;
end;
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity t1 is end;
architecture a of t1 is
  type state_t is (idle, run, done);
  type iarr is array (0 to 2) of integer;
  signal clk : std_logic := '0';
  signal q : unsigned(7 downto 0);
  signal i : integer := 0;
  signal r : real := 0.0;
  signal st : state_t := idle;
  signal t : time := 0 ns;
  signal s : string(1 to 3) := "abc";
  signal b : bit := '0';
  signal bv : bit_vector(3 downto 0) := "0000";
  signal ia : iarr := (others => 0);
  signal glitch : std_logic := '0';
begin
  clk <= not clk after 5 ns when now < 200 ns;
  u: entity work.sub port map (clk, q);
  process (clk) begin
    if rising_edge(clk) then
      i <= i + 3; r <= r + 0.5; t <= t + 1500 ps; b <= not b;
      bv <= not bv;
      ia(1) <= ia(1) - 7;
      st <= state_t'val((state_t'pos(st) + 1) mod 3);
      s <= s(2 to 3) & s(1);
      glitch <= '1';
    end if;
  end process;
  glitch <= '0' when glitch = '1';
end;
