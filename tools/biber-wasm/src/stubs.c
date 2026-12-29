/* What Perl refers to and Biber never uses: there are no processes and no signals. */
#include "EXTERN.h"
#include "perl.h"
#include "XSUB.h"
#include <errno.h>

int futimes(int fd, const struct timeval times[2]) { return 0; }
I32 do_aspawn(SV *really, SV **mark, SV **sp) { errno = ENOSYS; return -1; }
I32 do_spawn(char *command) { errno = ENOSYS; return -1; }
int sigsuspend(const sigset_t *mask) { errno = ENOSYS; return -1; }
char *cuserid(char *name) { return ""; }

/* `re` only needs its C code for debugging regular expressions, and XML::LibXML::Devel is a tool
   for finding memory leaks. */
XS(boot_re) { PL_stack_sp = PL_stack_base + POPMARK; }
XS(boot_XML__LibXML__Devel) { PL_stack_sp = PL_stack_base + POPMARK; }
