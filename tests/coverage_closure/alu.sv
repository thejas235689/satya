// Standalone synthetic unsigned ADD/SUB target, not a production CPU.
// MUTATION=1 drops a real SUB edge response; MUTATION=2 corrupts an ADD edge.
module closure_alu #(parameter int MUTATION = 0) (
    input logic clk, rst_n,
    input logic valid, op,
    input logic [7:0] a, b,
    output logic ready, response_valid,
    output logic [7:0] result,
    output logic flag
);
    logic [8:0] add_value;
    logic [7:0] calculated;
    logic calculated_flag;
    always_comb begin
        add_value = {1'b0, a} + {1'b0, b};
        calculated = op ? a - b : add_value[7:0];
        calculated_flag = op ? (a < b) : add_value[8];
    end
    assign ready = !response_valid;
    always_ff @(posedge clk) begin
        if (!rst_n) begin
            response_valid <= 1'b0;
            result <= 0;
            flag <= 0;
        end else begin
            response_valid <= 1'b0;
            if (valid && ready) begin
                response_valid <= !(MUTATION == 1 && op && calculated == 8'hff);
                result <= (MUTATION == 2 && !op && calculated == 8'hff)
                          ? calculated ^ 8'h01 : calculated;
                flag <= calculated_flag;
            end
        end
    end
endmodule

module closure_tb #(parameter int MUTATION = 0);
    logic clk = 0, rst_n = 0, valid = 0, op = 0;
    logic [7:0] a = 0, b = 0;
    logic ready, response_valid, flag;
    logic [7:0] result;
    int unsigned x, y, opcode;
    int cycle = 0;
    closure_alu #(.MUTATION(MUTATION)) dut (.*);
    always #5 clk = ~clk;

    // Pin monitor is independent of stimulus and expected results. It records
    // only actual accepted request and actual valid response cycles.
    always @(posedge clk) begin
        cycle = cycle + 1;
        if (rst_n && valid && ready)
            $display("REQ %0d %0d %0d %0d", cycle, op, a, b);
        if (rst_n && response_valid)
            $display("RESP %0d %0d %0d", cycle, result, flag);
    end

    initial begin
        if (!$value$plusargs("op=%d", opcode) || !$value$plusargs("a=%d", x)
            || !$value$plusargs("b=%d", y) || opcode > 1 || x > 255 || y > 255)
            $fatal(1, "invalid stimulus");
        repeat (2) @(negedge clk);
        rst_n = 1;
        a = x[7:0]; b = y[7:0]; op = opcode[0]; valid = 1;
        @(negedge clk);
        valid = 0;
        // Finish on a fixed bound even if actual response is missing. The
        // external scoreboard—not a pass marker in this testbench—decides.
        repeat (4) @(negedge clk);
        $finish;
    end
endmodule
