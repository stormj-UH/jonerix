/*
 * Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
 * doing business as LAVA GOAT SOFTWARE. All rights reserved.
 * SPDX-License-Identifier: MIT
 *
 * fakedns -- a DNS server for the getent tests.
 *
 * It answers UDP queries on 127.0.0.1 from the table below.  Several of
 * the names it hands out are ones no honest server would: they carry
 * shell metacharacters, a newline, terminal escape sequences.  A DNS
 * name is a sequence of length-prefixed labels and a label may hold any
 * byte, so this is exactly what a hostile or compromised server can
 * send, and what getent must not pass on.
 *
 *   usage: fakedns [port]        (default 53)
 *
 * Every name below is <label>.example.test; only the first label varies.
 */

#include <sys/types.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <arpa/inet.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define T_A	1
#define T_CNAME	5
#define T_PTR	12
#define T_AAAA	28

#define RAW(s)	(s), sizeof(s) - 1

static const struct ptr {
	const char	*addr;		/* the address asked about */
	const char	*label;		/* first label of the answer */
	size_t		 len;
} ptrs[] = {
	{ "192.0.2.1",	 RAW("good-host") },
	{ "192.0.2.2",	 RAW("under_score") },
	{ "192.0.2.3",	 RAW("evil$(id)") },
	{ "192.0.2.4",	 RAW("a;reboot") },
	{ "192.0.2.5",	 RAW("evil\n10.0.0.1 trusted") },
	{ "192.0.2.6",	 RAW("esc\033[31m") },
	{ "192.0.2.7",	 RAW("c1\302\2331m") },
	{ "192.0.2.8",	 RAW("-rf") },
	{ "192.0.2.9",	 RAW("sp ace") },
	{ "192.0.2.10",	 RAW("back`tick`") },
	{ "192.0.2.11",	 RAW("9lives") },
	{ "2001:db8::1", RAW("good6") },
	{ "2001:db8::2", RAW("evil6|x") },
};

static const struct fwd {
	const char	*label;		/* first label of the name asked */
	const char	*cname;		/* first label of its CNAME, or NULL */
	size_t		 cname_len;
	const char	*a;		/* IPv4 address, or NULL */
	const char	*aaaa;		/* IPv6 address, or NULL */
} fwds[] = {
	{ "plain",	NULL, 0,		"192.0.2.20", "2001:db8::20" },
	{ "v4only",	NULL, 0,		"192.0.2.21", NULL },
	{ "alias",	RAW("canon-name"),	"192.0.2.22", NULL },
	{ "badcname",	RAW("c1\302\2331m"),	"192.0.2.23", NULL },
	{ "shcname",	RAW("x$(id)"),		"192.0.2.24", NULL },
};

/* The reverse-lookup name of a textual address, as it appears in a query. */
static void
arpa_name(const char *addr, char *out, size_t len)
{
	unsigned char b[16];
	char *p = out;
	int i;

	if (inet_pton(AF_INET, addr, b) == 1) {
		snprintf(out, len, "%u.%u.%u.%u.in-addr.arpa",
		    b[3], b[2], b[1], b[0]);
		return;
	}
	inet_pton(AF_INET6, addr, b);
	for (i = 15; i >= 0; i--)
		p += sprintf(p, "%x.%x.", b[i] & 15, b[i] >> 4);
	strcpy(p, "ip6.arpa");
}

/* Append <label>.example.test in wire format; returns the new length. */
static size_t
put_name(unsigned char *buf, size_t n, const char *label, size_t len)
{
	buf[n++] = (unsigned char)len;
	memcpy(buf + n, label, len);
	n += len;
	memcpy(buf + n, "\7example\4test", 14);	/* includes the root label */
	return n + 14;
}

/* Append a resource record header whose owner is at offset `owner`. */
static size_t
put_rr(unsigned char *buf, size_t n, size_t owner, int type, size_t rdlen)
{
	buf[n++] = 0xc0 | (unsigned char)(owner >> 8);
	buf[n++] = (unsigned char)owner;
	buf[n++] = 0;
	buf[n++] = (unsigned char)type;
	buf[n++] = 0;
	buf[n++] = 1;			/* class IN */
	buf[n++] = 0; buf[n++] = 0; buf[n++] = 0; buf[n++] = 60;	/* TTL */
	buf[n++] = (unsigned char)(rdlen >> 8);
	buf[n++] = (unsigned char)rdlen;
	return n;
}

int
main(int argc, char **argv)
{
	unsigned char q[512], r[1024];
	char qname[256], want[128];
	struct sockaddr_in sin, from;
	socklen_t fromlen;
	size_t i, n, qend, owner, at;
	ssize_t got;
	int s, type, answers, known;

	memset(&sin, 0, sizeof(sin));
	sin.sin_family = AF_INET;
	sin.sin_port = htons(argc > 1 ? (unsigned short)atoi(argv[1]) : 53);
	sin.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	if ((s = socket(AF_INET, SOCK_DGRAM, 0)) < 0 ||
	    bind(s, (struct sockaddr *)&sin, sizeof(sin)) < 0) {
		perror("fakedns");
		return 1;
	}
	/* The caller waits for this line before it sends queries. */
	puts("fakedns ready");
	fflush(stdout);

	for (;;) {
		fromlen = sizeof(from);
		got = recvfrom(s, q, sizeof(q), 0, (struct sockaddr *)&from,
		    &fromlen);
		if (got < 17)
			continue;
		/* One question: lower-cased dotted name, type, class. */
		for (i = 12, n = 0; i < (size_t)got && q[i] != 0; ) {
			size_t l = q[i++];
			if (l > 63 || i + l > (size_t)got || n + l + 2 > sizeof(qname))
				break;
			if (n > 0)
				qname[n++] = '.';
			while (l-- > 0) {
				char c = (char)q[i++];
				qname[n++] = c >= 'A' && c <= 'Z' ? c + 32 : c;
			}
		}
		qname[n] = '\0';
		if (i + 5 > (size_t)got || q[i] != 0)
			continue;
		type = q[i + 1] << 8 | q[i + 2];
		qend = i + 5;

		memcpy(r, q, qend);
		r[2] = 0x84 | (q[2] & 1);	/* response, authoritative, RD */
		r[3] = 0x80;			/* RA, NOERROR */
		r[6] = r[7] = r[8] = r[9] = r[10] = r[11] = 0;
		n = qend;
		answers = known = 0;

		if (type == T_PTR) {
			for (i = 0; i < sizeof(ptrs) / sizeof(ptrs[0]); i++) {
				arpa_name(ptrs[i].addr, want, sizeof(want));
				if (strcmp(qname, want) != 0)
					continue;
				known = 1;
				n = put_rr(r, n, 12, T_PTR, ptrs[i].len + 15);
				n = put_name(r, n, ptrs[i].label, ptrs[i].len);
				answers++;
			}
		}
		for (i = 0; i < sizeof(fwds) / sizeof(fwds[0]); i++) {
			const struct fwd *f = &fwds[i];
			const char *addr = type == T_A ? f->a : f->aaaa;
			size_t alen = type == T_A ? 4 : 16;

			snprintf(want, sizeof(want), "%s.example.test", f->label);
			if (strcmp(qname, want) != 0)
				continue;
			known = 1;
			if (type != T_A && type != T_AAAA)
				break;
			owner = 12;
			if (f->cname != NULL) {
				n = put_rr(r, n, 12, T_CNAME, f->cname_len + 15);
				owner = n;
				n = put_name(r, n, f->cname, f->cname_len);
				answers++;
			}
			if (addr != NULL) {
				at = put_rr(r, n, owner, type, alen);
				inet_pton(type == T_A ? AF_INET : AF_INET6, addr, r + at);
				n = at + alen;
				answers++;
			}
			break;
		}
		if (!known)
			r[3] |= 3;		/* NXDOMAIN */
		r[7] = (unsigned char)answers;
		sendto(s, r, n, 0, (struct sockaddr *)&from, fromlen);
	}
}
