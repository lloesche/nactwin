/*
 * Layout fix for the head unit's EGLIBC 2.11 dynamic loader.
 *
 * When binding eagerly, that ld.so relocates .rel.dyn and .rel.plt as one contiguous range,
 * as GNU ld always laid them out. lld places .ARM.exidx between the two, so the old loader
 * reads the unwind index as relocations and never binds the PLT slots. Guest code is built
 * with panic = "abort" and never unwinds, so the index is simply dropped.
 *
 * For the same reason, what Rust's core refers to for unwinding is never called.
 */
PROVIDE_HIDDEN(_Unwind_Resume = 0);
SECTIONS
{
  /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) }
}
INSERT AFTER .text;
