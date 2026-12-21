/*
 * <linux/openat2.h> for builds whose kernel headers predate Linux 5.6
 * (jonerix-headers 4.19.88). shadow 4.20.4 and later include it for
 * newuidmap/newgidmap. Same layout and values as the kernel's UAPI header;
 * the shadow recipe puts this directory on the include path only when the
 * system headers lack it.
 */
#ifndef _UAPI_LINUX_OPENAT2_H
#define _UAPI_LINUX_OPENAT2_H

#include <stdint.h>

struct open_how {
	uint64_t flags;
	uint64_t mode;
	uint64_t resolve;
};

#define RESOLVE_NO_XDEV		0x01
#define RESOLVE_NO_MAGICLINKS	0x02
#define RESOLVE_NO_SYMLINKS	0x04
#define RESOLVE_BENEATH		0x08
#define RESOLVE_IN_ROOT		0x10
#define RESOLVE_CACHED		0x20

#endif
