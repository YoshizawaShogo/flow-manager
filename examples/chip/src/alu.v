module alu(input [7:0] a, b, output [7:0] y);
  `include "defs.vh"
  assign y = a + b;
endmodule
