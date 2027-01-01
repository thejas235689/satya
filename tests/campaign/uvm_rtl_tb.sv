// Real generated satya_campaign_seq -> driver -> reference DMA RTL.
// The driver never receives the independent scoreboard's expected manifest.
interface dma_uvm_pins(input logic clk);
  timeunit 1ns; timeprecision 1ps;
  logic reset=1;
  logic [31:0] case_tag='1;
  logic [1:0] start=0, direction=0, busy, valid, bank, done;
  logic [4:0] count[2], offset[2];
  logic [3:0] inspect_addr=0, beat_addr[2];
  logic [31:0] beat_data[2], inspect_a[2], inspect_b[2];
  logic inspect_valid=0, case_end=0, bad_command=0;
endinterface

module dma_uvm_rtl_tb;
  timeunit 1ns; timeprecision 1ps;
  import uvm_pkg::*;
  import satya_campaign_pkg::*;
  `include "uvm_macros.svh"

  // 1 us/cycle makes the generated +/-2us skew exactly +/-2 pin cycles.
  logic clk=0;
  always #500ns clk=~clk;
  dma_uvm_pins pins(clk);
  logic [1:0] raw_valid, raw_done;
  logic [31:0] raw_data[2];
  logic duplicate_pending=0;
  string fault_mode="none";
  for (genvar i=0;i<2;i++) begin : lanes
    dma_lane #(.LANE(i), .NONZERO_B(1)) dut(
      .clk(clk), .reset(pins.reset), .start(pins.start[i]),
      .direction(pins.direction[i]), .count(pins.count[i]), .offset(pins.offset[i]),
      .case_tag(pins.case_tag), .inspect_addr(pins.inspect_addr),
      .busy(pins.busy[i]), .beat_valid(raw_valid[i]), .beat_bank(pins.bank[i]),
      .done(raw_done[i]), .beat_addr(pins.beat_addr[i]), .beat_data(raw_data[i]),
      .inspect_a(pins.inspect_a[i]), .inspect_b(pins.inspect_b[i])
    );
    // Explicit test-only wiring faults at the observation boundary, not
    // fabricated log events or changes to the scoreboard's expectations.
    assign pins.done[i]=raw_done[i];
    assign pins.valid[i]=(raw_valid[i] && !(fault_mode=="missing" && i==0 && pins.case_tag==0))
       || (fault_mode=="duplicate" && i==0 && pins.case_tag==0 && duplicate_pending);
    assign pins.beat_data[i]=raw_data[i] ^
       ((fault_mode=="corrupt" && i==0 && pins.case_tag==0 && raw_valid[i]) ? 32'h1 : 32'h0);
  end
  always_ff @(posedge clk)
    if (pins.reset) duplicate_pending<=0;
    else duplicate_pending<=raw_done[0];

  typedef enum { EV_RESET, EV_ACCEPT, EV_BLOCKED, EV_OVERLAP, EV_BEAT,
                 EV_DONE, EV_MEMORY, EV_END } event_kind;
  class dma_pin_event extends uvm_object;
    event_kind kind;
    int unsigned tag, lane, cycle;
    int direction, beats, offset, addr;
    logic [31:0] data, a, b;
    function new(string name="pin_event"); super.new(name); endfunction
  endclass

  class dma_rtl_driver extends uvm_driver #(satya_request);
    `uvm_component_utils(dma_rtl_driver)
    virtual dma_uvm_pins vif;
    int unsigned lane_id;
    function new(string name,uvm_component parent); super.new(name,parent); endfunction
    function void build_phase(uvm_phase phase);
      super.build_phase(phase);
      if (!uvm_config_db#(virtual dma_uvm_pins)::get(this,"","vif",vif))
        `uvm_fatal("DMA_DRIVER_CONFIG","missing interface")
    endfunction
    task run_phase(uvm_phase phase);
      forever begin
        seq_item_port.get_next_item(req);
        if (req.lane!=lane_id) `uvm_fatal("DMA_DRIVER_ROUTE","wrong lane")
        case (req.action)
          "reset_dma": begin
            if (lane_id!=0 || vif.busy!=0)
              `uvm_fatal("DMA_DRIVER_RESET","reset during transfer or wrong lane")
            @(negedge vif.clk);
            vif.case_tag=req.case_id;
            vif.reset=1;
            @(negedge vif.clk);
            vif.reset=0;
          end
          "move_dma": begin
            int cycles;
            if (req.case_id!=vif.case_tag || req.fields.num()!=3 ||
                !req.fields.exists("beats") || !req.fields.exists("write_en") ||
                !req.fields.exists("offset_words") || !req.claims.exists("channel_r") ||
                !req.exclusive.exists("channel_r") || !req.exclusive["channel_r"] ||
                req.claims["channel_r"]!=lane_id)
              `uvm_fatal("DMA_DRIVER_ROUTE","invalid generated move request or lock route")
            if (req.fields["beats"]<1 || req.fields["beats"]>16 ||
                req.fields["write_en"]<0 || req.fields["write_en"]>1 ||
                req.fields["offset_words"]<0 ||
                req.fields["offset_words"]+req.fields["beats"]>16)
              `uvm_fatal("DMA_DRIVER_RANGE","invalid generated transfer")
            @(negedge vif.clk);
            cycles=0;
            while (vif.busy[lane_id]) begin
              @(negedge vif.clk);
              cycles++;
              if(cycles>20) `uvm_fatal("DMA_DRIVER_TIMEOUT","command busy timeout")
            end
            // Only the real generated sequence item drives the transfer.
            vif.direction[lane_id]=1'(req.fields["write_en"]);
            vif.count[lane_id]=5'(req.fields["beats"]);
            vif.offset[lane_id]=5'(req.fields["offset_words"]);
            if(vif.bad_command && req.case_id==0 && lane_id==0)
              vif.direction[lane_id]=~vif.direction[lane_id];
            vif.start[lane_id]=1;
            @(negedge vif.clk);
            if (!vif.busy[lane_id])
              `uvm_fatal("DMA_DRIVER_ACCEPT","DUT did not accept command")
            // Actual command backpressure: try a distinctly wrong command
            // while the lane is busy. It must not replace the live command.
            // This DUT has no beat-ready input; no beat-level stall claim.
            vif.direction[lane_id]=~1'(req.fields["write_en"]);
            vif.count[lane_id]=1;
            vif.offset[lane_id]=15;
            @(negedge vif.clk);
            vif.start[lane_id]=0;
            cycles=0;
            while(vif.busy[lane_id]) begin
              @(negedge vif.clk);
              cycles++;
              if(cycles>20) `uvm_fatal("DMA_DRIVER_TIMEOUT","transfer timeout")
            end
            if(!vif.done[lane_id])
              `uvm_fatal("DMA_DRIVER_DONE","busy fell without completion")
          end
          "check_dma": begin
            if (lane_id!=0 || req.fields["active_channels"]!=2 || vif.busy!=0)
              `uvm_fatal("DMA_DRIVER_CHECK","check before both transfers complete")
            for(int j=0;j<16;j++) begin
              @(negedge vif.clk);
              vif.inspect_valid=1;
              vif.inspect_addr=4'(j);
            end
            @(negedge vif.clk);
            vif.inspect_valid=0;
            vif.case_end=1;
            @(negedge vif.clk);
            vif.case_end=0;
          end
          default: `uvm_fatal("DMA_DRIVER_ACTION",req.action)
        endcase
        // Return *actual completion* to the generated sequence. Shift away
        // from the clock edge so generated delays align deterministically.
        #1ns;
        req.ok=1;
        seq_item_port.item_done();
      end
    endtask
  endclass

  // Monitor only virtual-interface pins. In particular it never consumes
  // sequence items, driver fields, the manifest, or inferred beat counts.
  class dma_rtl_monitor extends uvm_monitor;
    `uvm_component_utils(dma_rtl_monitor)
    virtual dma_uvm_pins vif;
    uvm_analysis_port #(dma_pin_event) ap;
    int unsigned cycle=0, last_reset='1;
    function new(string name,uvm_component parent);
      super.new(name,parent); ap=new("ap",this);
    endfunction
    function void build_phase(uvm_phase phase);
      super.build_phase(phase);
      if(!uvm_config_db#(virtual dma_uvm_pins)::get(this,"","vif",vif))
        `uvm_fatal("DMA_MONITOR_CONFIG","missing interface")
    endfunction
    function dma_pin_event make_event(event_kind kind,int lane=0);
      dma_pin_event e=new();
      e.kind=kind; e.tag=vif.case_tag; e.lane=lane; e.cycle=cycle;
      return e;
    endfunction
    task run_phase(uvm_phase phase);
      forever begin
        @(posedge vif.clk);
        cycle++;
        // Command acceptance uses the pre-NBA busy value at the actual
        // sampling edge, just as the RTL's start && !busy condition does.
        if (vif.reset && vif.case_tag!='1 && vif.case_tag!=last_reset) begin
          last_reset=vif.case_tag;
          ap.write(make_event(EV_RESET));
        end else if (!vif.reset) begin
          if (vif.busy==2'b11) begin
            ap.write(make_event(EV_OVERLAP));
            $display("OVERLAP %0d %0d",vif.case_tag,cycle);
          end
          for(int i=0;i<2;i++) if(vif.start[i]) begin
            dma_pin_event e=make_event(vif.busy[i] ? EV_BLOCKED : EV_ACCEPT,i);
            e.direction=int'(vif.direction[i]);
            e.beats=int'(vif.count[i]);
            e.offset=int'(vif.offset[i]);
            ap.write(e);
            $display("%s %0d %0d %0d %0d %0d %0d",
                     vif.busy[i] ? "BLOCKED" : "ACCEPT",e.tag,i,cycle,e.direction,e.beats,e.offset);
          end
        end
        // Sample actual registered DUT outputs only after NBAs settle.
        #1ns;
        if(!vif.reset) begin
          for(int i=0;i<2;i++) begin
            if(vif.valid[i]) begin
              dma_pin_event e=make_event(EV_BEAT,i);
              e.direction=int'(vif.bank[i]); e.addr=int'(vif.beat_addr[i]); e.data=vif.beat_data[i];
              ap.write(e);
              $display("BEAT %0d %0d %0d %0d %0d %0d",e.tag,i,cycle,e.direction,e.addr,e.data);
            end
            if(vif.done[i]) begin
              ap.write(make_event(EV_DONE,i));
              $display("DONE %0d %0d %0d",vif.case_tag,i,cycle);
            end
            if(vif.inspect_valid) begin
              dma_pin_event e=make_event(EV_MEMORY,i);
              e.addr=int'(vif.inspect_addr); e.a=vif.inspect_a[i]; e.b=vif.inspect_b[i];
              ap.write(e);
              $display("MEM %0d %0d %0d %0d %0d",e.tag,i,e.addr,e.a,e.b);
            end
          end
          if(vif.case_end) ap.write(make_event(EV_END));
        end
      end
    endtask
  endclass

  class dma_rtl_scoreboard extends uvm_component;
    `uvm_component_utils(dma_rtl_scoreboard)
    uvm_analysis_imp #(dma_pin_event,dma_rtl_scoreboard) obs;
    // This expected plan is read separately from JSON-manifest-derived
    // records. It is never routed to or read by the pin driver.
    int exp_dir[24][2], exp_beats[24][2], exp_offset[24][2], exp_delay[24][2];
    int current=-1, verified=0;
    int accept_at[2], blocked[2], nbeat[2], ndone[2], nmem[2], overlap;
    int commands=0, rejected=0, beats=0, completions=0, readbacks=0, total_overlap=0;
    int forward_nonzero=0, reverse_nonzero=0;
    bit open_case=0;
    function new(string name,uvm_component parent);
      super.new(name,parent); obs=new("obs",this);
    endfunction
    function void build_phase(uvm_phase phase);
      string path;
      int f,n,c,d0,b0,o0,s0,d1,b1,o1,s1;
      super.build_phase(phase);
      if(!$value$plusargs("expected=%s",path))
        `uvm_fatal("DMA_SB_CONFIG","expected manifest-plan file required")
      f=$fopen(path,"r");
      if(!f) `uvm_fatal("DMA_SB_CONFIG","cannot open expected plan")
      for(int row=0;row<24;row++) begin
        n=$fscanf(f,"%d %d %d %d %d %d %d %d %d\n",c,d0,b0,o0,s0,d1,b1,o1,s1);
        if(n!=9 || c!=row) `uvm_fatal("DMA_SB_CONFIG","invalid expected case row")
        exp_dir[row][0]=d0; exp_dir[row][1]=d1;
        exp_beats[row][0]=b0; exp_beats[row][1]=b1;
        exp_offset[row][0]=o0; exp_offset[row][1]=o1;
        exp_delay[row][0]=s0; exp_delay[row][1]=s1;
        for(int i=0;i<2;i++)
          if(!(exp_dir[row][i] inside {0,1}) || !(exp_beats[row][i] inside {1,2,15,16}) ||
             exp_offset[row][i]<0 || exp_offset[row][i]+exp_beats[row][i]>16 ||
             !(exp_delay[row][i] inside {0,2}))
            `uvm_fatal("DMA_SB_CONFIG","invalid expected fields")
      end
      n=$fscanf(f,"%d",c);
      if(n!=-1) `uvm_fatal("DMA_SB_CONFIG","unexpected trailing plan content")
      $fclose(f);
    endfunction
    function logic [31:0] initial_a(int c,int lane,int addr);
      return 32'((c+1)*1024+lane*16+addr);
    endfunction
    function logic [31:0] initial_b(int c,int lane,int addr);
      return 32'hA5000000 | initial_a(c,lane,addr);
    endfunction
    function int min2(int a,int b); return a<b?a:b; endfunction
    function int max2(int a,int b); return a>b?a:b; endfunction
    function void write(dma_pin_event e);
      int lane, exp_addr, expected_overlap;
      logic [31:0] expected_data, expected_a, expected_b;
      bit touched;
      lane=int'(e.lane);
      if(e.kind==EV_RESET) begin
        if(open_case || e.tag!=verified || e.tag>=24)
          `uvm_fatal("DMA_SB_ORDER","unexpected reset/case ordering")
        current=int'(e.tag); open_case=1; overlap=0;
        foreach(accept_at[i]) begin
          accept_at[i]=-1; blocked[i]=0; nbeat[i]=0; ndone[i]=0; nmem[i]=0;
        end
        return;
      end
      if(!open_case || int'(e.tag)!=current || lane<0 || lane>=2)
        `uvm_fatal("DMA_SB_ORDER","observation outside current case")
      case(e.kind)
        EV_ACCEPT: begin
          if(accept_at[lane]>=0 || e.direction!=exp_dir[current][lane] ||
             e.beats!=exp_beats[current][lane] || e.offset!=exp_offset[current][lane])
            `uvm_fatal("DMA_SB_COMMAND",$sformatf("case %0d lane %0d unexpected accepted command",current,lane))
          accept_at[lane]=int'(e.cycle); commands++;
        end
        EV_BLOCKED: begin
          if(accept_at[lane]<0 || int'(e.cycle)!=accept_at[lane]+1 || blocked[lane]!=0 ||
             e.direction==exp_dir[current][lane] || e.beats!=1 || e.offset!=15)
            `uvm_fatal("DMA_SB_BUSY","wrong or repeated busy-cycle probe")
          blocked[lane]++; rejected++;
        end
        EV_OVERLAP: overlap++;
        EV_BEAT: begin
          exp_addr=exp_offset[current][lane]+nbeat[lane];
          expected_data=exp_dir[current][lane] ? initial_a(current,lane,exp_addr) : initial_b(current,lane,exp_addr);
          if(accept_at[lane]<0 || nbeat[lane]>=exp_beats[current][lane] || ndone[lane]!=0 ||
             int'(e.cycle)!=accept_at[lane]+nbeat[lane]+1 ||
             e.direction!=exp_dir[current][lane] || e.addr!=exp_addr || e.data!==expected_data)
            `uvm_fatal("DMA_SB_BEAT",$sformatf("case %0d lane %0d beat %0d mismatch",current,lane,nbeat[lane]))
          nbeat[lane]++; beats++;
          if(e.data!=0) begin
            if(e.direction) forward_nonzero++;
            else reverse_nonzero++;
          end
        end
        EV_DONE: begin
          if(ndone[lane]!=0 || nbeat[lane]!=exp_beats[current][lane] ||
             int'(e.cycle)!=accept_at[lane]+exp_beats[current][lane])
            `uvm_fatal("DMA_SB_DONE",$sformatf("case %0d lane %0d completion count/timing mismatch",current,lane))
          ndone[lane]++; completions++;
        end
        EV_MEMORY: begin
          touched=e.addr>=exp_offset[current][lane] &&
                  e.addr<exp_offset[current][lane]+exp_beats[current][lane];
          expected_a=(touched && !exp_dir[current][lane]) ? initial_b(current,lane,e.addr) : initial_a(current,lane,e.addr);
          expected_b=(touched && exp_dir[current][lane]) ? initial_a(current,lane,e.addr) : initial_b(current,lane,e.addr);
          if(ndone[0]!=1 || ndone[1]!=1 || nmem[lane]>=16 || e.addr!=nmem[lane] ||
             e.a!==expected_a || e.b!==expected_b)
            `uvm_fatal("DMA_SB_MEMORY",$sformatf("case %0d lane %0d address %0d readback mismatch",current,lane,e.addr))
          nmem[lane]++; readbacks+=2;
        end
        EV_END: begin
          for(int i=0;i<2;i++)
            if(accept_at[i]<0 || blocked[i]!=1 || nbeat[i]!=exp_beats[current][i] ||
               ndone[i]!=1 || nmem[i]!=16)
              `uvm_fatal("DMA_SB_CASE","missing accepted/blocked command, beats, done or readback")
          if(accept_at[1]-accept_at[0]!=exp_delay[current][1]-exp_delay[current][0])
            `uvm_fatal("DMA_SB_SKEW","actual command skew mismatch")
          expected_overlap=max2(0,min2(accept_at[0]+exp_beats[current][0],accept_at[1]+exp_beats[current][1])
                                -max2(accept_at[0],accept_at[1]));
          if(overlap!=expected_overlap)
            `uvm_fatal("DMA_SB_OVERLAP","actual busy interval overlap mismatch")
          total_overlap+=overlap;
          verified++; open_case=0;
        end
        default: `uvm_fatal("DMA_SB_ORDER","unknown monitor event")
      endcase
    endfunction
  endclass

  class dma_rtl_uvm_test extends uvm_test;
    `uvm_component_utils(dma_rtl_uvm_test)
    uvm_sequencer #(satya_request) sqr[2];
    dma_rtl_driver drv[2];
    dma_rtl_monitor mon;
    dma_rtl_scoreboard sb;
    function new(string name,uvm_component parent); super.new(name,parent); endfunction
    function void build_phase(uvm_phase phase);
      super.build_phase(phase);
      foreach(sqr[i]) begin
        sqr[i]=new($sformatf("sqr%0d",i),this);
        drv[i]=new($sformatf("drv%0d",i),this);
        drv[i].lane_id=i;
      end
      mon=new("monitor",this);
      sb=new("scoreboard",this);
    endfunction
    function void connect_phase(uvm_phase phase);
      foreach(sqr[i]) drv[i].seq_item_port.connect(sqr[i].seq_item_export);
      mon.ap.connect(sb.obs);
    endfunction
    task run_phase(uvm_phase phase);
      phase.raise_objection(this);
      for(int cid=0;cid<24;cid++) begin
        satya_campaign_seq seq=new("generated");
        seq.case_id=cid;
        foreach(sqr[i]) seq.lanes.push_back(sqr[i]);
        seq.start(null);
      end
      if(sb.open_case || sb.verified!=24 || sb.commands!=48 || sb.rejected!=48 ||
         sb.beats!=408 || sb.completions!=48 || sb.readbacks!=1536 || sb.total_overlap!=176 ||
         sb.forward_nonzero!=204 || sb.reverse_nonzero!=204)
        `uvm_fatal("DMA_SB_TOTAL",$sformatf("missing observations: cases=%0d commands=%0d blocked=%0d beats=%0d done=%0d words=%0d overlap=%0d forward_nonzero=%0d reverse_nonzero=%0d",
              sb.verified,sb.commands,sb.rejected,sb.beats,sb.completions,sb.readbacks,sb.total_overlap,sb.forward_nonzero,sb.reverse_nonzero))
      `uvm_info("DMA_RTL_UVM_PASS", $sformatf("cases=%0d commands=%0d busy_rejections=%0d beats=%0d completions=%0d readback_words=%0d overlap_cycles=%0d forward_nonzero=%0d reverse_nonzero=%0d",
                 sb.verified,sb.commands,sb.rejected,sb.beats,sb.completions,sb.readbacks,sb.total_overlap,sb.forward_nonzero,sb.reverse_nonzero),UVM_NONE)
      phase.drop_objection(this);
    endtask
  endclass

  initial begin
    void'($value$plusargs("fault=%s",fault_mode));
    if (!(fault_mode inside {"none","command","corrupt","missing","duplicate"}))
      $fatal(1,"unknown fault mode");
    pins.bad_command=(fault_mode=="command");
    uvm_config_db#(virtual dma_uvm_pins)::set(null,"*","vif",pins);
    run_test("dma_rtl_uvm_test");
  end
  initial #10ms $fatal(1,"DMA UVM RTL watchdog");
endmodule
