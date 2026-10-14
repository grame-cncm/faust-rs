// interleave.lib: every public function instantiated through the `#### Test`
// entry of its documentation, so the documented examples are compiled by the
// test suite. Generated from the library documentation, and checked against
// it by crates/compiler/tests/library_docs.rs: regenerate when a Test entry
// changes.
//
// Requires -I libraries (project-local interleave.lib, which imports nothing).
//
// Outputs: the outputs of every Test entry, in library order.

il = library("interleave.lib");

frame_clock_test = il.frame_clock(4);
frame_clock_hop_test = il.frame_clock_hop(8, 2);
serialize_in_test = (+(1) ~ _) : il.serialize_in(4);
up0_test = il.up0(il.frame_clock(4), (+(1) ~ _));
serialize_out_test = (+(1) ~ _) : il.serialize_in(4) : il.serialize_out(4, il.frame_clock(4));
interleave_test = (+(1) ~ _) : il.interleave(4, par(i, 4, *(i + 1)));
interleave_hop_test = (+(1) ~ _) : il.interleave_hop(8, 4, par(i, 8, *(0.5)));

process = frame_clock_test, frame_clock_hop_test, serialize_in_test, up0_test, serialize_out_test, interleave_test, interleave_hop_test;
