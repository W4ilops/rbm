/* Native fixture B: shadows `inc` (the first object loaded wins) and adds a
 * native only it has. */
#include "bm.h"

__attribute__((constructor)) static void up(void) { puts("B: constructor"); }
__attribute__((destructor)) static void down(void) { puts("B: destructor"); }

EXPORT Err bm_inc(Bm *bm)
{
    if (bm->stack_size < 1) return ERR_STACK_UNDERFLOW;
    bm->stack[bm->stack_size - 1].as_u64 += 100;
    return ERR_OK;
}
EXPORT Err bm_only_b(Bm *bm)
{
    if (bm->stack_size >= BM_STACK_CAPACITY) return ERR_STACK_OVERFLOW;
    bm->stack[bm->stack_size++].as_u64 = 4242;
    return ERR_OK;
}
