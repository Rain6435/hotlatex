/* Parts of LuaTeX that WebAssembly has no operating system for. */
#include <lua.h>

/* Never called without `--socket`. */
int luaopen_socket_core(lua_State *L) {
    lua_newtable(L);
    return 1;
}
