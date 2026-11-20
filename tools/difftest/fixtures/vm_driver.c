/* Differential driver for the VM: runs cases read from stdin on the pinned
 * reference implementation and prints the final machine state. Compiled by
 * `difftest vm` against upstream sources in a scratch directory; never built
 * inside upstream/. With the argument `layout` it prints sizeof/offsetof.
 *
 * Three natives are registered in every case: 0 pushes 42 (ERR_STACK_OVERFLOW
 * when full), 1 returns ERR_STACK_UNDERFLOW, 2 returns ERR_DIV_BY_ZERO. The
 * Rust side of `difftest vm` defines the same three.
 *
 * Case (one line, numbers in hex except the limit):
 *   n (op operand){n}  m word{m}  k (addr byte){k}  limit
 * Result (one line):
 *   ERR_NAME ip halt sp word{sp} fnv(memory[0..128]) fnv(memory[end-128..end])
 */
#include <inttypes.h>
#include <stddef.h>
#include "bm.h"

static Bm bm;

static Err native_push42(Bm *b)
{
    if (b->stack_size >= BM_STACK_CAPACITY) return ERR_STACK_OVERFLOW;
    b->stack[b->stack_size++].as_u64 = 42;
    return ERR_OK;
}

static Err native_underflow(Bm *b)
{
    (void) b;
    return ERR_STACK_UNDERFLOW;
}

static Err native_div_by_zero(Bm *b)
{
    (void) b;
    return ERR_DIV_BY_ZERO;
}

static uint64_t fnv(const uint8_t *p, size_t n)
{
    uint64_t h = 0xcbf29ce484222325ull;
    for (size_t i = 0; i < n; ++i) {
        h ^= p[i];
        h *= 0x100000001b3ull;
    }
    return h;
}

int main(int argc, char **argv)
{
    if (argc > 1 && strcmp(argv[1], "layout") == 0) {
        printf("sizeof %zu\n", sizeof(Bm));
#define F(x) printf(#x " %zu\n", offsetof(Bm, x))
        F(stack); F(stack_size); F(program); F(program_size); F(ip); F(natives);
        F(natives_size); F(externals); F(externals_size); F(memory);
        F(expected_memory_size); F(halt);
        return 0;
    }

    uint64_t n;
    while (scanf("%" SCNx64, &n) == 1) {
        memset(&bm, 0, sizeof(bm));
        bm_push_native(&bm, native_push42);
        bm_push_native(&bm, native_underflow);
        bm_push_native(&bm, native_div_by_zero);
        for (uint64_t i = 0; i < n; ++i) {
            uint64_t op, operand;
            if (scanf("%" SCNx64 "%" SCNx64, &op, &operand) != 2) return 2;
            bm.program[i].type = (Inst_Type) op;
            bm.program[i].operand.as_u64 = operand;
        }
        bm.program_size = n;
        uint64_t m;
        if (scanf("%" SCNx64, &m) != 1) return 2;
        for (uint64_t i = 0; i < m; ++i) {
            if (scanf("%" SCNx64, &bm.stack[i].as_u64) != 1) return 2;
        }
        bm.stack_size = m;
        uint64_t k;
        if (scanf("%" SCNx64, &k) != 1) return 2;
        for (uint64_t i = 0; i < k; ++i) {
            uint64_t addr, byte;
            if (scanf("%" SCNx64 "%" SCNx64, &addr, &byte) != 2) return 2;
            bm.memory[addr] = (uint8_t) byte;
        }
        int limit;
        if (scanf("%d", &limit) != 1) return 2;

        Err err = bm_execute_program(&bm, limit);

        printf("%s %" PRIx64 " %d %" PRIu64, err == ERR_OK ? "ERR_OK" : err_as_cstr(err),
               bm.ip, bm.halt ? 1 : 0, bm.stack_size);
        for (uint64_t i = 0; i < bm.stack_size; ++i) printf(" %" PRIx64, bm.stack[i].as_u64);
        printf(" %" PRIx64 " %" PRIx64 "\n", fnv(bm.memory, 128),
               fnv(bm.memory + BM_MEMORY_CAPACITY - 128, 128));
        fflush(stdout);
    }
    return 0;
}
