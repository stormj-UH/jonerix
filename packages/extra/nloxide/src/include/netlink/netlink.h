#pragma once
/* Pull the kernel UAPI for struct nlmsghdr, nlattr, nlmsgerr, sockaddr_nl.
 * Callers like hostapd/wpa_supplicant also include <linux/rtnetlink.h>
 * which brings in <linux/netlink.h>, so redefining those structs here
 * causes compile errors. Inherit them from the kernel header instead. */
#include <linux/netlink.h>
#include <stdint.h>
#include <stddef.h>
struct nl_sock;
struct nl_cb;
struct nl_msg;
struct nl_cache;
#define NL_OK   0
#define NL_SKIP 1
#define NL_STOP 2
#ifndef NLM_F_REQUEST
#define NLM_F_REQUEST  1
#endif
#ifndef NLM_F_MULTI
#define NLM_F_MULTI    2
#endif
#ifndef NLM_F_ACK
#define NLM_F_ACK      4
#endif
#ifndef NLM_F_ECHO
#define NLM_F_ECHO     8
#endif
#ifndef NLM_F_DUMP_INTR
#define NLM_F_DUMP_INTR 16
#endif
#ifndef NLM_F_ROOT
#define NLM_F_ROOT    0x100
#endif
#ifndef NLM_F_MATCH
#define NLM_F_MATCH   0x200
#endif
#ifndef NLM_F_DUMP
#define NLM_F_DUMP    (NLM_F_ROOT|NLM_F_MATCH)
#endif
#ifndef NLM_F_REPLACE
#define NLM_F_REPLACE 0x100
#endif
#ifndef NLM_F_EXCL
#define NLM_F_EXCL    0x200
#endif
#ifndef NLM_F_CREATE
#define NLM_F_CREATE  0x400
#endif
#ifndef NLM_F_APPEND
#define NLM_F_APPEND  0x800
#endif
#ifndef NLMSG_NOOP
#define NLMSG_NOOP    1
#endif
#ifndef NLMSG_ERROR
#define NLMSG_ERROR   2
#endif
#ifndef NLMSG_DONE
#define NLMSG_DONE    3
#endif
#ifndef NLMSG_OVERRUN
#define NLMSG_OVERRUN 4
#endif
#ifndef NLMSG_HDRLEN
#define NLMSG_HDRLEN  16
#endif
#ifndef NLMSG_ALIGN
#define NLMSG_ALIGN(n)  (((n)+3)&~3)
#endif
#ifndef NLMSG_LENGTH
#define NLMSG_LENGTH(n) (NLMSG_HDRLEN+(n))
#endif
#ifndef NLMSG_SPACE
#define NLMSG_SPACE(n)  NLMSG_ALIGN(NLMSG_LENGTH(n))
#endif
#ifndef NLA_HDRLEN
#define NLA_HDRLEN  4
#endif
#ifndef NLA_ALIGN
#define NLA_ALIGN(n) (((n)+3)&~3)
#endif
#ifndef NLA_F_NESTED
#define NLA_F_NESTED 0x8000
#endif
#ifndef NLA_F_NET_BYTEORDER
#define NLA_F_NET_BYTEORDER 0x4000
#endif
#ifndef NLA_TYPE_MASK
#define NLA_TYPE_MASK (~(NLA_F_NESTED|NLA_F_NET_BYTEORDER))
#endif
typedef int (*nl_recvmsg_msg_cb_t)(struct nl_msg *, void *);
typedef int (*nl_recvmsg_err_cb_t)(struct sockaddr_nl *, struct nlmsgerr *, void *);
enum nl_cb_kind  { NL_CB_DEFAULT=0, NL_CB_VERBOSE=1, NL_CB_DEBUG=2, NL_CB_CUSTOM=3 };
enum nl_cb_type  { NL_CB_VALID=0, NL_CB_FINISH=1, NL_CB_OVERRUN=2, NL_CB_SKIPPED=3,
                   NL_CB_ACK=4, NL_CB_MSG_IN=5, NL_CB_MSG_OUT=6, NL_CB_INVALID=7,
                   NL_CB_SEQ_CHECK=8, NL_CB_SEND_ACK=9, NL_CB_DUMP_INTR=10 };
/* NLE_* error codes */
#define NLE_SUCCESS      0
#define NLE_FAILURE      1
#define NLE_INTR         2
#define NLE_BAD_SOCK     3
#define NLE_AGAIN        4
#define NLE_NOMEM        5
#define NLE_EXIST        6
#define NLE_INVAL        7
#define NLE_RANGE        8
#define NLE_MSGSIZE      9
#define NLE_OPNOTSUPP    10
#define NLE_AF_NOSUPPORT 11
#define NLE_OBJ_NOTFOUND 12
#define NLE_NOATTR       13
#define NLE_MISSING_ATTR 14
#define NLE_AF_MISMATCH  15
#define NLE_SEQ_MISMATCH 16
#define NLE_MSG_OVERFLOW 17
#define NLE_MSG_TRUNC    18
#define NLE_NOADDR       19
#define NLE_SRCRT_NOSUPPORT 20
#define NLE_MSG_TOOSHORT 21
#define NLE_MSGTYPE_NOSUPPORT 22
#define NLE_OBJ_MISMATCH 23
#define NLE_NOCACHE      24
#define NLE_BUSY         25
#define NLE_PROTO        26
#define NLE_NOACCESS     27
#define NLE_PERM         28
#define NLE_PKTLOC_FILE  29
#define NLE_PARSE_ERR    30
#define NLE_NODEV        31
#define NLE_IMMUTABLE    32
#define NLE_DUMP_INTR    33
#define NLE_ATTRSIZE     34
struct nl_sock *nl_socket_alloc(void);
struct nl_sock *nl_socket_alloc_cb(struct nl_cb *);
void nl_socket_free(struct nl_sock *);
int  nl_socket_get_fd(const struct nl_sock *);
uint32_t nl_socket_get_local_port(const struct nl_sock *);
void nl_socket_disable_seq_check(struct nl_sock *);
void nl_socket_disable_auto_ack(struct nl_sock *);
void nl_socket_enable_auto_ack(struct nl_sock *);
int  nl_socket_add_membership(struct nl_sock *, int group);
int  nl_socket_drop_membership(struct nl_sock *, int group);
int  nl_socket_set_buffer_size(struct nl_sock *, int rx, int tx);
int  nl_socket_set_nonblocking(struct nl_sock *);
int  nl_socket_modify_cb(struct nl_sock *, int type, int kind, nl_recvmsg_msg_cb_t, void *);
int  nl_socket_modify_err_cb(struct nl_sock *, int kind, nl_recvmsg_err_cb_t, void *);
struct nl_cb *nl_socket_get_cb(const struct nl_sock *);
void nl_socket_set_cb(struct nl_sock *, struct nl_cb *);
int  nl_connect(struct nl_sock *, int proto);
void nl_close(struct nl_sock *);
int  nl_send(struct nl_sock *, struct nl_msg *);
int  nl_send_auto(struct nl_sock *, struct nl_msg *);
int  nl_send_auto_complete(struct nl_sock *, struct nl_msg *);
int  nl_send_sync(struct nl_sock *, struct nl_msg *);
int  nl_recvmsgs(struct nl_sock *, struct nl_cb *);
int  nl_recvmsgs_default(struct nl_sock *);
int  nl_wait_for_ack(struct nl_sock *);
struct nl_cb *nl_cb_alloc(int kind);
struct nl_cb *nl_cb_clone(struct nl_cb *);
struct nl_cb *nl_cb_get(struct nl_cb *);
void nl_cb_put(struct nl_cb *);
int  nl_cb_set(struct nl_cb *, int type, int kind, nl_recvmsg_msg_cb_t, void *);
int  nl_cb_err(struct nl_cb *, int kind, nl_recvmsg_err_cb_t, void *);
struct nl_msg *nlmsg_alloc(void);
struct nl_msg *nlmsg_alloc_simple(int type, int flags);
void nlmsg_free(struct nl_msg *);
struct nlmsghdr *nlmsg_hdr(struct nl_msg *);
void *nlmsg_data(const struct nlmsghdr *);
int   nlmsg_datalen(const struct nlmsghdr *);
int   nlmsg_attrlen(const struct nlmsghdr *, int hdrlen);
struct nlattr *nlmsg_attrdata(const struct nlmsghdr *, int hdrlen);
int   nlmsg_parse(const struct nlmsghdr *, int hdrlen, struct nlattr **tb, int maxtype, const void *policy);
struct nlattr *nlmsg_find_attr(const struct nlmsghdr *, int hdrlen, int type);
struct nlmsghdr *nlmsg_put(struct nl_msg *, uint32_t pid, uint32_t seq, int type, int payload, int flags);
void *nlmsg_reserve(struct nl_msg *, size_t len, size_t pad);
int   nlmsg_append(struct nl_msg *, const void *data, size_t len, size_t pad);
int   nla_put(struct nl_msg *, int type, int len, const void *data);
int   nla_put_u8(struct nl_msg *, int type, uint8_t v);
int   nla_put_u16(struct nl_msg *, int type, uint16_t v);
int   nla_put_u32(struct nl_msg *, int type, uint32_t v);
int   nla_put_u64(struct nl_msg *, int type, uint64_t v);
int   nla_put_string(struct nl_msg *, int type, const char *str);
int   nla_put_flag(struct nl_msg *, int type);
struct nlattr *nla_nest_start(struct nl_msg *, int type);
int   nla_nest_end(struct nl_msg *, struct nlattr *start);
void  nla_nest_cancel(struct nl_msg *, struct nlattr *start);
uint8_t  nla_get_u8(const struct nlattr *);
uint16_t nla_get_u16(const struct nlattr *);
uint32_t nla_get_u32(const struct nlattr *);
uint64_t nla_get_u64(const struct nlattr *);
const char *nla_get_string(const struct nlattr *);
int   nla_type(const struct nlattr *);
void *nla_data(const struct nlattr *);
int   nla_len(const struct nlattr *);
int   nla_ok(const struct nlattr *, int rem);
struct nlattr *nla_next(const struct nlattr *, int *rem);
int   nla_parse(struct nlattr **tb, int maxtype, const struct nlattr *head, int len, const void *policy);
int   nla_parse_nested(struct nlattr **tb, int maxtype, const struct nlattr *attr, const void *policy);
struct nlattr *nla_find(const struct nlattr *head, int len, int type);
int   nla_total_size(int payload);
int   nla_attr_size(int payload);
const char *nl_geterror(int err);
/* signed getters and misc put/get completions */
int8_t   nla_get_s8(const struct nlattr *);
int16_t  nla_get_s16(const struct nlattr *);
int32_t  nla_get_s32(const struct nlattr *);
int64_t  nla_get_s64(const struct nlattr *);
int nla_put_s8(struct nl_msg *, int type, int8_t v);
int nla_put_s16(struct nl_msg *, int type, int16_t v);
int nla_put_s32(struct nl_msg *, int type, int32_t v);
int nla_put_s64(struct nl_msg *, int type, int64_t v);
int nla_put_nested(struct nl_msg *, int type, const struct nl_msg *src);
uint64_t nla_get_msecs(const struct nlattr *);
int      nla_put_msecs(struct nl_msg *, int type, uint64_t ms);
int      nla_get_flag(const struct nlattr *);
/* message extras */
struct nl_msg *nlmsg_alloc_size(size_t max);
int            nlmsg_total_size(int payload);
void           nlmsg_get(struct nl_msg *);
int            nlmsg_size(int payload);
int            nlmsg_padlen(int payload);
int            nlmsg_valid_hdr(const struct nlmsghdr *, int hdrlen);
int            nlmsg_ok(const struct nlmsghdr *, int remaining);
struct nlmsghdr *nlmsg_next(struct nlmsghdr *, int *remaining);
/* attribute extras */
int    nla_is_nested(const struct nlattr *);
int    nla_padlen(int payload);
struct nlattr *nla_reserve(struct nl_msg *, int type, int len);
int    nla_validate(const struct nlattr *head, int len, int maxtype, const void *policy);
int    nla_memcpy(void *dst, const struct nlattr *, int count);
size_t nla_strlcpy(char *dst, const struct nlattr *, size_t dstsize);
int    nla_memcmp(const struct nlattr *, const void *data, size_t size);
int    nla_strcmp(const struct nlattr *, const char *str);
char  *nla_strdup(const struct nlattr *);
/* capabilities: none are advertised */
int nl_has_capability(int capability);
/* nl_cache */
void nl_cache_free(struct nl_cache *);
/* netlink attribute policy types (used by nla_parse's policy arg) */
enum {
    NLA_UNSPEC=0, NLA_U8=1, NLA_U16=2, NLA_U32=3, NLA_U64=4,
    NLA_STRING=5, NLA_FLAG=6, NLA_MSECS=7, NLA_NESTED=8,
    NLA_NESTED_ARRAY=9, NLA_NUL_STRING=10, NLA_BINARY=11,
    NLA_S8=12, NLA_S16=13, NLA_S32=14, NLA_S64=15,
    NLA_BITFIELD32=16, NLA_REJECT=17, NLA_BE16=18, NLA_BE32=19,
    NLA_SINT=20, NLA_UINT=21, __NLA_TYPE_MAX,
};
#define NLA_TYPE_MAX (__NLA_TYPE_MAX - 1)
struct nla_policy { uint16_t type; uint16_t minlen; uint16_t maxlen; };
/* nla_for_each_nested(pos, nla, rem) - iterates nested attributes */
#define nla_for_each_nested(pos, nla, rem) \
    for (pos = (struct nlattr *)nla_data(nla), rem = nla_len(nla); \
         nla_ok(pos, rem); \
         pos = nla_next(pos, &(rem)))
/* nla_for_each_attr(pos, head, len, rem) - iterates a flat attribute list */
#define nla_for_each_attr(pos, head, len, rem) \
    for (pos = head, rem = len; \
         nla_ok(pos, rem); \
         pos = nla_next(pos, &(rem)))
