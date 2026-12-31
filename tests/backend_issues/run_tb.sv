`include "generated.sv"
module run_tb;
  import uvm_pkg::*;
  class satya_generated_types_test extends uvm_test;
    `uvm_component_utils(satya_generated_types_test)
    function new(string name, uvm_component parent);
      super.new(name, parent);
    endfunction
    task run_phase(uvm_phase phase);
      mem_write_a_seq seq;
      control_seq control;
      int expected;
      phase.raise_objection(this);
      expected = $test$plusargs("WRONG_EXPECTATION") ? 21 : 23;
      seq = mem_write_a_seq::type_id::create("seq");
      // Independent testbench writes inherited/claim members before starting.
      seq.chan.chan_id = 11;
      seq.cfg.speed = 5;
      seq.burst = 3;
      seq.start(null);
      if (seq.chan.chan_id != 11 || seq.cfg.speed != 5 || seq.burst != 3 ||
          seq.is_secure != 7 || seq.rw_cfg.speed != 13 || seq.rw_cfg.nested.number != 9 ||
          seq.read_buf.len != 4 || seq.out_stream.data != expected)
        `uvm_fatal("SATYA_TYPES_MISMATCH", "Generated class data or body mismatch")
      control = control_seq::type_id::create("control");
      control.start(null);
      if (control.v != 13)
        `uvm_fatal("SATYA_TYPES_MISMATCH", "Generated procedural control mismatch")
      `uvm_info("SATYA_TYPES_PASS", "Package, inheritance, three directions and procedural body checked", UVM_NONE)
      phase.drop_objection(this);
    endtask
  endclass
  initial run_test("satya_generated_types_test");
endmodule
