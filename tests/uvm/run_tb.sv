`include "generated.sv"
module run_tb;
  import uvm_pkg::*;
  class satya_generated_test extends uvm_test;
    `uvm_component_utils(satya_generated_test)
    function new(string name, uvm_component parent);
      super.new(name, parent);
    endfunction
    task run_phase(uvm_phase phase);
      control_seq seq;
      phase.raise_objection(this);
      seq = control_seq::type_id::create("seq");
      seq.start(null);
      if (seq.v != 13)
        `uvm_fatal("SATYA_CONTROL_MISMATCH", $sformatf("Expected 13, got %0d", seq.v))
      `uvm_info("SATYA_CONTROL_PASS", "Generated sequence reached v=13", UVM_NONE)
      phase.drop_objection(this);
    endtask
  endclass
  initial run_test("satya_generated_test");
endmodule
