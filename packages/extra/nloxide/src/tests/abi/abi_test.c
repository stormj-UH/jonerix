/*
 * C ABI test for nloxide: compiled against the shipped headers and linked
 * against the shipped libnl-3/libnl-genl-3, the way hostapd and
 * wpa_supplicant use them.
 *
 *   cc -I<include> abi_test.c -L<lib> -lnl-genl-3 -lnl-3 && ./a.out
 *
 * Every predicate the libnl API documents as returning int must hand back
 * a full C int.  On x86_64 the predicates are called with garbage in RAX,
 * so a library that writes only AL (a Rust bool) fails here.
 *
 * SPDX-License-Identifier: BSD-2-Clause
 */
#include <netlink/netlink.h>
#include <netlink/genl/genl.h>
#include <netlink/genl/ctrl.h>
#include <netlink/genl/family.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* The header must declare these with an int result. */
#define RETURNS_INT(expr) _Generic((expr), int: 1, default: 0)
_Static_assert(RETURNS_INT(nla_ok((const struct nlattr *)0, 0)), "nla_ok returns int");
_Static_assert(RETURNS_INT(nla_get_flag((const struct nlattr *)0)), "nla_get_flag returns int");
_Static_assert(RETURNS_INT(nla_is_nested((const struct nlattr *)0)), "nla_is_nested returns int");
_Static_assert(RETURNS_INT(nlmsg_ok((const struct nlmsghdr *)0, 0)), "nlmsg_ok returns int");
_Static_assert(RETURNS_INT(nlmsg_valid_hdr((const struct nlmsghdr *)0, 0)), "nlmsg_valid_hdr returns int");
_Static_assert(RETURNS_INT(genlmsg_valid_hdr((const struct nlmsghdr *)0, 0)), "genlmsg_valid_hdr returns int");
_Static_assert(RETURNS_INT(nl_has_capability(0)), "nl_has_capability returns int");
_Static_assert(RETURNS_INT(nlmsg_total_size(0)), "nlmsg_total_size returns int");

static int failures;
static int checks;

#define CHECK(cond) do { \
	checks++; \
	if (!(cond)) { \
		failures++; \
		fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); \
	} \
} while (0)

#if defined(__x86_64__)
/* Call fn(a, b) with RAX full of garbage, as a caller's earlier code may
 * leave it.  A callee that sets only AL leaves the garbage in EAX. */
static int call_dirty(const void *fn, uintptr_t a, uintptr_t b)
{
	register uintptr_t rdi __asm__("rdi") = a;
	register uintptr_t rsi __asm__("rsi") = b;
	register const void *r11 __asm__("r11") = fn;
	uintptr_t rax;

	__asm__ volatile(
		"mov %%rsp, %%r12\n\t"
		"sub $128, %%rsp\n\t"
		"and $-16, %%rsp\n\t"
		"movabs $0x5a5a5a5a5a5a5a5a, %%rax\n\t"
		"call *%%r11\n\t"
		"mov %%r12, %%rsp\n\t"
		: "=a"(rax), "+D"(rdi), "+S"(rsi), "+r"(r11)
		:
		: "r12", "rcx", "rdx", "r8", "r9", "r10", "memory", "cc",
		  "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7",
		  "xmm8", "xmm9", "xmm10", "xmm11", "xmm12", "xmm13", "xmm14",
		  "xmm15");
	return (int)rax;
}
#define PRED1(fn, a) call_dirty((const void *)(fn), (uintptr_t)(a), 0)
#define PRED2(fn, a, b) call_dirty((const void *)(fn), (uintptr_t)(a), (uintptr_t)(intptr_t)(b))
#else
#define PRED1(fn, a) (fn)(a)
#define PRED2(fn, a, b) (fn)(a, b)
#endif

enum {
	A_U8 = 1, A_U32_AS_U8, A_S8, A_BIN, A_NULSTR, A_FLAG, A_NEST, A_ABSENT_FLAG,
	A_MAX = A_ABSENT_FLAG,
};

static void test_genl_message(void)
{
	static const unsigned char blob[5] = { 1, 2, 3, 4, 5 };
	struct nla_policy pol[A_MAX + 1];
	struct nlattr *tb[A_MAX + 1];
	struct nl_msg *msg;
	struct nlmsghdr *hdr;
	struct nlattr *nest, *pos;
	void *user;
	int rem, n;

	msg = nlmsg_alloc();
	CHECK(msg != NULL);
	if (!msg)
		return;
	user = genlmsg_put(msg, 0, 0, 0x1c, 0, 0, 1, 0);
	CHECK(user != NULL);
	CHECK(nla_put_u8(msg, A_U8, 7) == 0);
	CHECK(nla_put_u32(msg, A_U32_AS_U8, 0x01020304) == 0);
	CHECK(nla_put_s8(msg, A_S8, -5) == 0);
	CHECK(nla_put(msg, A_BIN, sizeof(blob), blob) == 0);
	CHECK(nla_put_string(msg, A_NULSTR, "wlan0") == 0);
	CHECK(nla_put_flag(msg, A_FLAG) == 0);
	nest = nla_nest_start(msg, A_NEST);
	CHECK(nest != NULL);
	CHECK(nla_put_u16(msg, 1, 11) == 0);
	CHECK(nla_put_u16(msg, 2, 22) == 0);
	CHECK(nla_nest_end(msg, nest) >= 0);

	hdr = nlmsg_hdr(msg);
	CHECK(PRED2(genlmsg_valid_hdr, hdr, 0) == 1);
	CHECK(PRED2(genlmsg_valid_hdr, hdr, 1 << 20) == 0);
	CHECK(PRED2(nlmsg_valid_hdr, hdr, 4) == 1);
	CHECK(PRED2(nlmsg_valid_hdr, hdr, 1 << 20) == 0);
	CHECK(PRED2(nlmsg_ok, hdr, (int)hdr->nlmsg_len) == 1);
	CHECK(PRED2(nlmsg_ok, hdr, 8) == 0);

	memset(pol, 0, sizeof(pol));
	pol[A_U8].type = NLA_U8;
	pol[A_U32_AS_U8].type = NLA_U8;     /* wider than the policy: accepted */
	pol[A_S8].type = NLA_S8;
	pol[A_BIN].type = NLA_BINARY;
	pol[A_BIN].maxlen = 8;
	pol[A_NULSTR].type = NLA_NUL_STRING;
	pol[A_FLAG].type = NLA_FLAG;
	pol[A_NEST].type = NLA_NESTED;
	pol[A_ABSENT_FLAG].type = NLA_FLAG;
	CHECK(genlmsg_parse(hdr, 0, tb, A_MAX, pol) == 0);

	CHECK(tb[A_U8] && nla_get_u8(tb[A_U8]) == 7);
	CHECK(tb[A_S8] && nla_get_s8(tb[A_S8]) == -5);
	CHECK(tb[A_BIN] && nla_len(tb[A_BIN]) == (int)sizeof(blob) &&
	      memcmp(nla_data(tb[A_BIN]), blob, sizeof(blob)) == 0);
	CHECK(tb[A_NULSTR] && strcmp(nla_get_string(tb[A_NULSTR]), "wlan0") == 0);
	CHECK(PRED1(nla_get_flag, tb[A_FLAG]) == 1);
	CHECK(tb[A_ABSENT_FLAG] == NULL);
	CHECK(PRED1(nla_get_flag, tb[A_ABSENT_FLAG]) == 0);
	CHECK(PRED1(nla_is_nested, tb[A_NEST]) == 1);
	CHECK(PRED1(nla_is_nested, tb[A_U8]) == 0);

	n = 0;
	if (tb[A_NEST]) {
		nla_for_each_nested(pos, tb[A_NEST], rem)
			n += nla_get_u16(pos);
	}
	CHECK(n == 33);

	/* nlmsg_get takes a reference: the first free must not release it */
	nlmsg_get(msg);
	nlmsg_free(msg);
	CHECK(nlmsg_hdr(msg)->nlmsg_len == hdr->nlmsg_len);
	nlmsg_free(msg);
}

static void test_attribute_bounds(void)
{
	/* nla_len 0x0300 claims far more than the 16 bytes that remain:
	 * nla_ok must say 0, not leave the length in EAX. */
	union {
		uint32_t align;
		unsigned char b[16];
	} buf;
	struct nlattr *a = (struct nlattr *)buf.b;

	memset(&buf, 0, sizeof(buf));
	a->nla_len = 0x0300;
	a->nla_type = 1;
	CHECK(PRED2(nla_ok, a, 16) == 0);
	a->nla_len = 8;
	CHECK(PRED2(nla_ok, a, 16) == 1);
	CHECK(PRED2(nla_ok, a, 2) == 0);
	CHECK(PRED1(nl_has_capability, 1) == 0);
}

struct ndmsg_like {
	unsigned char family, pad1;
	unsigned short pad2;
	int ifindex;
	unsigned short state;
	unsigned char flags, type;
};

static void test_rtnetlink_append(void)
{
	struct ndmsg_like nd;
	static const unsigned char mac[6] = { 2, 0, 0, 0, 0, 1 };
	struct nl_msg *msg;
	struct nlmsghdr *hdr;
	struct nlattr *attr;

	_Static_assert(sizeof(nd) == 12, "ndmsg is 12 bytes");
	memset(&nd, 0, sizeof(nd));
	msg = nlmsg_alloc_simple(28 /* RTM_NEWNEIGH */, NLM_F_CREATE);
	CHECK(msg != NULL);
	if (!msg)
		return;
	CHECK(nlmsg_append(msg, &nd, sizeof(nd), NLMSG_ALIGNTO) == 0);
	CHECK(nla_put(msg, 2 /* NDA_LLADDR */, sizeof(mac), mac) == 0);
	hdr = nlmsg_hdr(msg);
	/* the attribute follows the 12-byte header directly */
	attr = (struct nlattr *)((unsigned char *)nlmsg_data(hdr) + NLMSG_ALIGN(sizeof(nd)));
	CHECK(attr->nla_type == 2 && attr->nla_len == 4 + sizeof(mac));
	CHECK(hdr->nlmsg_len == NLMSG_HDRLEN + 12 + NLA_ALIGN(4 + sizeof(mac)));
	CHECK(nlmsg_find_attr(hdr, sizeof(nd), 2) == attr);
	nlmsg_free(msg);
}

static void test_sizes(void)
{
	CHECK(nlmsg_total_size(1) == NLMSG_HDRLEN + 4);
	CHECK(nlmsg_size(3) == NLMSG_HDRLEN + 3);
	CHECK(nlmsg_padlen(3) == 1);
	CHECK(nla_total_size(5) == 12);
	CHECK(nla_attr_size(5) == 9);
	CHECK(nla_padlen(5) == 3);
}

int main(void)
{
	test_genl_message();
	test_attribute_bounds();
	test_rtnetlink_append();
	test_sizes();
	if (failures) {
		fprintf(stderr, "nloxide ABI test: %d of %d checks failed\n", failures, checks);
		return 1;
	}
	printf("nloxide ABI test: %d checks passed\n", checks);
	return 0;
}
