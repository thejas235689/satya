module campaign_tb;
  timeunit 1ns;
  timeprecision 1ps;
  import uvm_pkg::*;
  import satya_campaign_pkg::*;
  `include "uvm_macros.svh"

  class dma_driver extends uvm_driver #(satya_request);
    `uvm_component_utils(dma_driver)
    int unsigned lane_id;
    static int unsigned active, done_mask, checks, max_active;
    static time started[2];
    function new(string name, uvm_component parent);
      super.new(name,parent);
    endfunction
    task run_phase(uvm_phase phase);
      forever begin
        seq_item_port.get_next_item(req);
        if (req.lane != lane_id) `uvm_fatal("ROUTE", "wrong DMA lane")
        case (req.action)
          "reset_dma": begin
            if (active != 0 || checks != req.case_id) `uvm_fatal("RESET", "bad ordering")
            done_mask=0;
            max_active=0;
          end
          "move_dma": begin
            longint expected[4]='{1,2,15,16};
            if (req.fields.num()!=3 || req.fields["beats"]!=expected[req.case_id/6] ||
                req.fields["write_en"]!=((longint'(req.case_id)/3)%2) ||
                req.fields["offset_words"]<0 || req.fields["offset_words"]+req.fields["beats"]>16 ||
                !req.exclusive["channel_r"] || req.claims["channel_r"]!=lane_id)
              `uvm_fatal("FIELDS", "constraint or channel mismatch")
            $display("DMA_OBS %0d %0d %0d %0d %0d",req.case_id,req.step_id,
                     req.fields["beats"],req.fields["write_en"],req.fields["offset_words"]);
            started[lane_id]=$time;
            active++;
            if (active>max_active) max_active=active;
            #5us;
            active--;
            done_mask |= (1<<lane_id);
          end
          "check_dma": begin
            time expected_skew;
            expected_skew=2us;
            if (req.fields["active_channels"]!=2 || done_mask!=3 || active!=0 || max_active!=2)
              `uvm_fatal("JOIN", "missing overlap or premature check")
            case (req.case_id%3)
              0: if (started[0]!=started[1]+expected_skew) `uvm_fatal("SKEW", "lane 0")
              1: if (started[0]!=started[1]) `uvm_fatal("SKEW", "aligned")
              2: if (started[1]!=started[0]+expected_skew) `uvm_fatal("SKEW", "lane 1")
            endcase
            checks++;
          end
          default: `uvm_fatal("UNKNOWN",req.action)
        endcase
        req.ok=1;
        seq_item_port.item_done();
      end
    endtask
  endclass

  class campaign_test extends uvm_test;
    `uvm_component_utils(campaign_test)
    uvm_sequencer #(satya_request) sqr[2];
    dma_driver drv[2];
    function new(string name, uvm_component parent);
      super.new(name,parent);
    endfunction
    function void build_phase(uvm_phase phase);
      super.build_phase(phase);
      foreach(sqr[i]) begin
        sqr[i]=new($sformatf("sqr%0d",i),this);
        drv[i]=new($sformatf("drv%0d",i),this);
        drv[i].lane_id=i;
      end
    endfunction
    function void connect_phase(uvm_phase phase);
      foreach(sqr[i]) drv[i].seq_item_port.connect(sqr[i].seq_item_export);
    endfunction
    task run_phase(uvm_phase phase);
      phase.raise_objection(this);
      for (int i=0;i<24;i++) begin
        satya_campaign_seq seq;
        seq=new("dma");
        seq.case_id=i;
        foreach(sqr[j]) seq.lanes.push_back(sqr[j]);
        seq.start(null);
      end
      if (dma_driver::checks!=24) `uvm_fatal("COUNT","missing cases")
      `uvm_info("CAMPAIGN_PASS","24 DMA cases checked",UVM_NONE)
      phase.drop_objection(this);
    endtask
  endclass
  initial run_test("campaign_test");
  initial #1ms $fatal(1,"campaign watchdog");
endmodule
