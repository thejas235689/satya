`include "uvm_macros.svh"
package satya_campaign_pkg;
  timeunit 1ns;
  timeprecision 1ps;
  import uvm_pkg::*;

  class satya_request extends uvm_sequence_item;
    `uvm_object_utils(satya_request)
    int unsigned case_id, step_id, lane, width, group_id, delay_us;
    string action, component_path;
    longint signed fields[string];
    int unsigned claims[string];
    bit exclusive[string];
    // The driver must set ok before calling item_done().
    bit ok;
    function new(string name="satya_request");
      super.new(name);
    endfunction
  endclass

  class satya_send extends uvm_sequence #(satya_request);
    `uvm_object_utils(satya_send)
    function new(string name="satya_send");
      super.new(name);
    endfunction
    task body();
      start_item(req);
      finish_item(req);
      if (!req.ok)
        `uvm_fatal("SATYA_FAIL", $sformatf("case %0d step %0d %s failed", req.case_id, req.step_id, req.action))
    endtask
  endclass

  class satya_campaign_seq extends uvm_sequence #(uvm_sequence_item);
    `uvm_object_utils(satya_campaign_seq)
    uvm_sequencer #(satya_request) lanes[$];
    satya_request steps[$];
    int unsigned case_id;
    function new(string name="satya_campaign_seq");
      super.new(name);
    endfunction

    task send_lane(int first, int stop, int unsigned lane);
      for (int i=first; i<stop; i++) begin
        if (steps[i].lane == lane) begin
          satya_send item_seq;
          if (lane >= lanes.size() || lanes[lane] == null)
            `uvm_fatal("SATYA_CONFIG", $sformatf("missing sequencer %0d", lane))
          item_seq = new("item_seq");
          item_seq.req = steps[i];
          if (item_seq.req.delay_us != 0) #(item_seq.req.delay_us * 1us);
          item_seq.start(lanes[lane]);
        end
      end
    endtask

    // SATYA_LOADERS

    task body();
      int first, stop;
      steps.delete();
      case (case_id)
        // SATYA_CASES
        default: `uvm_fatal("SATYA_CONFIG", "unknown case_id")
      endcase
      first = 0;
      while (first < steps.size()) begin
        stop = first + 1;
        if (steps[first].width > 1) begin
          while (stop < steps.size() && steps[stop].group_id == steps[first].group_id
                 && steps[stop].width > 1) stop++;
        end
        case (steps[first].width)
          0: send_lane(first,stop,0);
          // SATYA_FORKS
          default: `uvm_fatal("SATYA_CONFIG", "invalid parallel width")
        endcase
        first = stop;
      end
      `uvm_info("SATYA_COMPLETE", $sformatf("case %0d completed",case_id), UVM_LOW)
    endtask
  endclass
endpackage
