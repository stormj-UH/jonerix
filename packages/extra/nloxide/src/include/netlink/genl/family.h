#pragma once
#include <netlink/genl/genl.h>
struct genl_family;
struct genl_family *genl_family_alloc(void);
void genl_family_put(struct genl_family *);
uint16_t genl_family_get_id(const struct genl_family *);
void genl_family_set_id(struct genl_family *, uint16_t);
const char *genl_family_get_name(const struct genl_family *);
void genl_family_set_name(struct genl_family *, const char *);
uint32_t genl_family_get_version(const struct genl_family *);
void genl_family_set_version(struct genl_family *, uint32_t);
uint32_t genl_family_get_hdrsize(const struct genl_family *);
void genl_family_set_hdrsize(struct genl_family *, uint32_t);
uint32_t genl_family_get_maxattr(const struct genl_family *);
void genl_family_set_maxattr(struct genl_family *, uint32_t);
