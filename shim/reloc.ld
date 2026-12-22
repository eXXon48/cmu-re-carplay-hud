/* The unit's loader (glibc 2.11) skips the first DT_RELCOUNT entries of .rel.plt unless it
 * directly follows .rel.dyn. The skipped calls stay unresolved, and the first one crashes. */
SECTIONS
{
  .rel.dyn : { *(.rel.dyn) }
  .rel.plt : { *(.rel.plt) }
}
INSERT AFTER .dynstr;
