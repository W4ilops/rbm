/* Native fixture A, compiled against the pinned upstream bm.h. Every native
 * checks the stack as the SDL example does. Output goes through C stdio. */
#include "bm.h"

#define NEED(n) do { if (bm->stack_size < (n)) return ERR_STACK_UNDERFLOW; } while (0)
#define TOP (bm->stack[bm->stack_size - 1])

static uint8_t *kept;

__attribute__((constructor)) static void up(void) { puts("A: constructor"); }
/* Runs at dlclose: the machine's memory must still exist (it is static upstream). */
__attribute__((destructor)) static void down(void)
{
    if (kept) printf("A: destructor, kept byte %u\n", *kept);
    else puts("A: destructor");
}

EXPORT Err bm_inc(Bm *bm) { NEED(1); TOP.as_u64 += 1; return ERR_OK; }
EXPORT Err bm_print_u64(Bm *bm) { NEED(1); printf("%" PRIu64 "\n", TOP.as_u64); bm->stack_size -= 1; return ERR_OK; }
/* [addr] -> prints the C string at that VM address */
EXPORT Err bm_say(Bm *bm) { NEED(1); printf("%s", (char *) (bm->memory + TOP.as_u64)); bm->stack_size -= 1; return ERR_OK; }
/* [addr len] -> [sum of bytes] */
EXPORT Err bm_sum_mem(Bm *bm)
{
    NEED(2);
    uint64_t addr = bm->stack[bm->stack_size - 2].as_u64, len = TOP.as_u64, s = 0;
    if (addr + len > BM_MEMORY_CAPACITY) return ERR_ILLEGAL_MEMORY_ACCESS;
    for (uint64_t i = 0; i < len; ++i) s += bm->memory[addr + i];
    bm->stack_size -= 1;
    TOP.as_u64 = s;
    return ERR_OK;
}
/* [addr len byte] -> [] */
EXPORT Err bm_fill(Bm *bm)
{
    NEED(3);
    uint64_t addr = bm->stack[bm->stack_size - 3].as_u64, len = bm->stack[bm->stack_size - 2].as_u64;
    if (addr + len > BM_MEMORY_CAPACITY) return ERR_ILLEGAL_MEMORY_ACCESS;
    memset(bm->memory + addr, (int) TOP.as_u64, len);
    bm->stack_size -= 3;
    return ERR_OK;
}
/* [ptr value]: store through an `external` pointer; [ptr] -> [byte]: load */
EXPORT Err bm_ptr_store(Bm *bm) { NEED(2); *(uint8_t *) bm->stack[bm->stack_size - 2].as_ptr = (uint8_t) TOP.as_u64; bm->stack_size -= 2; return ERR_OK; }
EXPORT Err bm_ptr_load(Bm *bm) { NEED(1); TOP.as_u64 = *(uint8_t *) TOP.as_ptr; return ERR_OK; }
/* Remember an external pointer past this call and use it in later ones. */
EXPORT Err bm_keep(Bm *bm) { NEED(1); kept = TOP.as_ptr; bm->stack_size -= 1; return ERR_OK; }
EXPORT Err bm_kept_load(Bm *bm)
{
    if (bm->stack_size >= BM_STACK_CAPACITY) return ERR_STACK_OVERFLOW;
    bm->stack[bm->stack_size++].as_u64 = *kept;
    return ERR_OK;
}
EXPORT Err bm_kept_store(Bm *bm) { NEED(1); *kept = (uint8_t) TOP.as_u64; bm->stack_size -= 1; return ERR_OK; }
EXPORT Err bm_fail_div(Bm *bm) { (void) bm; return ERR_DIV_BY_ZERO; }
EXPORT Err bm_fail_unknown(Bm *bm) { (void) bm; return (Err) 77; }
EXPORT Err bm_dump_stack_size(Bm *bm) { printf("stack_size=%" PRIu64 " ip=%" PRIu64 "\n", bm->stack_size, bm->ip); return ERR_OK; }
