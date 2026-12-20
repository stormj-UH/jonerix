#pragma once
#include <netlink/netlink.h>
struct genlmsghdr { uint8_t cmd; uint8_t version; uint16_t reserved; };
#define GENL_HDRLEN 4
int   genl_connect(struct nl_sock *);
void *genlmsg_put(struct nl_msg *, uint32_t pid, uint32_t seq, int family, int hdrlen, int flags, uint8_t cmd, uint8_t version);
struct genlmsghdr *genlmsg_hdr(const struct nlmsghdr *);
void *genlmsg_data(const struct genlmsghdr *);
struct nlattr *genlmsg_attrdata(const struct genlmsghdr *, int hdrlen);
int   genlmsg_attrlen(const struct genlmsghdr *, int hdrlen);
int   genlmsg_valid_hdr(const struct nlmsghdr *, int hdrlen);
int   genlmsg_parse(const struct nlmsghdr *, int hdrlen, struct nlattr **tb, int maxtype, const void *policy);
int   genl_send_simple(struct nl_sock *, int family, uint8_t cmd, uint8_t version, int flags);
