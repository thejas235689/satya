// Small two-lane DMA reference DUT. Each lane owns two 16-word memory banks.
module dma_lane (
    input logic clk, reset, start, direction,
    input logic [4:0] count, offset,
    input logic [31:0] case_tag,
    input logic [3:0] inspect_addr,
    output logic busy, beat_valid, beat_bank, done,
    output logic [3:0] beat_addr,
    output logic [31:0] beat_data, inspect_a, inspect_b
);
    parameter int LANE = 0;
    // Opt in to distinct nonzero reverse-path data for discrimination.
    // Keep the original default for independent existing consumers.
    parameter bit NONZERO_B = 0;
    logic [31:0] a [0:15], b [0:15];
    logic [4:0] cursor, remaining;
    logic dst;
    assign inspect_a = a[inspect_addr];
    assign inspect_b = b[inspect_addr];
    always_ff @(posedge clk) begin
        beat_valid <= 0;
        done <= 0;
        if (reset) begin
            busy <= 0;
            cursor <= 0;
            remaining <= 0;
            dst <= 0;
            beat_bank <= 0;
            beat_data <= 0;
            beat_addr <= 0;
            for (int i=0; i<16; i++) begin
                a[i] <= (case_tag+1)*1024 + LANE*16 + i;
                b[i] <= NONZERO_B ? (32'hA5000000 | ((case_tag+1)*1024 + LANE*16 + i)) : 0;
            end
        end else if (start && !busy) begin
            busy <= 1;
            cursor <= offset;
            remaining <= count;
            dst <= direction;
        end else if (busy) begin
            beat_valid <= 1;
            beat_bank <= dst;
            beat_addr <= cursor[3:0];
            beat_data <= dst ? a[cursor[3:0]] : b[cursor[3:0]];
            if (dst) b[cursor[3:0]] <= a[cursor[3:0]];
            else a[cursor[3:0]] <= b[cursor[3:0]];
            cursor <= cursor+1;
            remaining <= remaining-1;
            if (remaining==1) begin
                busy <= 0;
                done <= 1;
            end
        end
    end
endmodule

module dma_rtl_tb;
    timeunit 1ns; timeprecision 1ps;
    logic clk=0;
    always #5 clk=~clk;
    logic reset=1;
    logic [1:0] start=0, direction=0, busy, valid, bank, done;
    logic [4:0] count[2], offset[2];
    logic [31:0] tag=0;
    logic [3:0] inspect_addr=0, addr[2];
    logic [31:0] data[2], a[2], b[2];
    int cycle=0;
    string vectors;
    integer f, n, case_id, d0, n0, o0, s0, d1, n1, o1, s1, selected=-1;
    for(genvar i=0;i<2;i++) begin : lanes
        dma_lane #(.LANE(i), .NONZERO_B(1)) dut(clk,reset,start[i],direction[i],count[i],offset[i],
            tag,inspect_addr,busy[i],valid[i],bank[i],done[i],addr[i],data[i],a[i],b[i]);
    end
    // Monitor samples DUT output pins after each rising edge; it never reads
    // the driver vectors or sequence-item parameters as coverage observations.
    // Observe the command pins at their sampling edge, before NBA updates.
    // A common one-cycle delay on BOTH lanes must not pass merely because
    // the relative skew and final data look correct.
    always @(posedge clk)
        if (!reset)
            for (int i=0;i<2;i++)
                if (start[i])
                    $display("START %0d %0d %0d %0d %0d %0d %0d",
                             tag,i,cycle+1,direction[i],count[i],offset[i],busy[i]);
    always @(negedge clk) begin
        cycle=cycle+1;
        if (!reset)
            for(int i=0;i<2;i++) begin
                if(valid[i])
                    $display("BEAT %0d %0d %0d %0d %0d %0d",tag,i,cycle,bank[i],addr[i],data[i]);
                if(done[i])
                    $display("DONE %0d %0d %0d",tag,i,cycle);
            end
    end
    initial begin
        if (!$value$plusargs("vectors=%s",vectors)) $fatal(1,"vectors required");
        n=$value$plusargs("case=%d",selected);
        f=$fopen(vectors,"r");
        if(f==0) $fatal(1,"cannot open vectors");
        while (!$feof(f)) begin
            n=$fscanf(f,"%d %d %d %d %d %d %d %d %d\n",case_id,d0,n0,o0,s0,d1,n1,o1,s1);
            if(n==9 && (selected==-1 || selected==case_id)) begin
                @(posedge clk); #1; reset=1; tag=case_id;
                @(posedge clk); #1; reset=0;
                direction={1'(d1),1'(d0)};
                count[0]=5'(n0); count[1]=5'(n1);
                offset[0]=5'(o0); offset[1]=5'(o1);
                for(int j=0;j<=((s0>s1)?s0:s1)+18;j++) begin
                    @(posedge clk); #1;
                    start[0]=(j==s0); start[1]=(j==s1);
                end
                if (busy!=0) $fatal(1,"DMA timeout");
                // Read back every word from BOTH actual DUT banks, including
                // untouched addresses. A beat log alone cannot earn credit.
                for(int j=0;j<16;j++) begin
                    inspect_addr=4'(j); #1;
                    for(int i=0;i<2;i++)
                        $display("MEM %0d %0d %0d %0d %0d",tag,i,j,a[i],b[i]);
                end
                reset=1;
            end else if(n!=9 && n!=-1) $fatal(1,"malformed vectors");
        end
        $fclose(f); $finish;
    end
    initial #1000000 $fatal(1,"watchdog");
endmodule
