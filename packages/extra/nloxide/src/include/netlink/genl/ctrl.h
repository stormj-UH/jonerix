#pragma once
#include <netlink/genl/genl.h>
/* CTRL_* UAPI (matches linux/genetlink.h) */
#define GENL_ID_CTRL         0x10
enum {
    CTRL_CMD_UNSPEC       = 0,
    CTRL_CMD_NEWFAMILY    = 1,
    CTRL_CMD_DELFAMILY    = 2,
    CTRL_CMD_GETFAMILY    = 3,
    CTRL_CMD_NEWOPS       = 4,
    CTRL_CMD_DELOPS       = 5,
    CTRL_CMD_GETOPS       = 6,
    CTRL_CMD_NEWMCAST_GRP = 7,
    CTRL_CMD_DELMCAST_GRP = 8,
    CTRL_CMD_GETMCAST_GRP = 9,
    __CTRL_CMD_MAX,
};
#define CTRL_CMD_MAX (__CTRL_CMD_MAX - 1)
enum {
    CTRL_ATTR_UNSPEC        = 0,
    CTRL_ATTR_FAMILY_ID     = 1,
    CTRL_ATTR_FAMILY_NAME   = 2,
    CTRL_ATTR_VERSION       = 3,
    CTRL_ATTR_HDRSIZE       = 4,
    CTRL_ATTR_MAXATTR       = 5,
    CTRL_ATTR_OPS           = 6,
    CTRL_ATTR_MCAST_GROUPS  = 7,
    CTRL_ATTR_POLICY        = 8,
    CTRL_ATTR_OP_POLICY     = 9,
    CTRL_ATTR_OP            = 10,
    __CTRL_ATTR_MAX,
};
#define CTRL_ATTR_MAX (__CTRL_ATTR_MAX - 1)
enum {
    CTRL_ATTR_MCAST_GRP_UNSPEC = 0,
    CTRL_ATTR_MCAST_GRP_NAME   = 1,
    CTRL_ATTR_MCAST_GRP_ID     = 2,
    __CTRL_ATTR_MCAST_GRP_MAX,
};
#define CTRL_ATTR_MCAST_GRP_MAX (__CTRL_ATTR_MCAST_GRP_MAX - 1)
struct genl_family;
int genl_ctrl_alloc_cache(struct nl_sock *, struct nl_cache **result);
int genl_ctrl_resolve(struct nl_sock *, const char *name);
int genl_ctrl_resolve_grp(struct nl_sock *, const char *family, const char *grp);
struct genl_family *genl_ctrl_search(struct nl_cache *, int id);
struct genl_family *genl_ctrl_search_by_name(struct nl_cache *, const char *name);
uint16_t genl_family_get_id(const struct genl_family *);
const char *genl_family_get_name(const struct genl_family *);
void genl_family_put(struct genl_family *);
