// Dumps the reference instruction table, type lattice, conversion results and
// error names as text. Built against upstream sources by gen_fixtures.sh;
// nothing here is compiled into the Rust crates.
#include <math.h>
#include <stdio.h>
#include "bm.h"

static const char *tl(Type_List l, char *buf)
{
    buf[0] = 0;
    if (l.size == 0) { return "-"; }
    for (size_t i = 0; i < l.size; ++i) {
        strcat(buf, i ? "," : "");
        strcat(buf, type_name(l.types[i]));
    }
    return buf;
}

static const char *repr_name(Type_Repr r)
{
    static const char *n[] = {"any", "u64", "i64", "f64"};
    return n[r];
}

int main(int argc, char **argv)
{
    char a[128], b[128];
    if (argc > 1) {
        dump_type_hierarchy_as_dot(stdout);
        return 0;
    }
    for (Inst_Type t = 0; t < NUMBER_OF_INSTS; ++t) {
        Inst_Def d = get_inst_def(t);
        printf("inst %d %s %s %s %s\n", (int) t, d.name,
               d.has_operand ? type_name(d.operand_type) : "-",
               tl(d.input, a), tl(d.output, b));
    }
    for (Type t = 0; t < COUNT_TYPES; ++t) {
        printf("type %d %s %s %s\n", (int) t, type_name(t),
               type_name(supertype_of(t)), repr_name(type_repr_of(t)));
    }
    for (Type a_ = 0; a_ < COUNT_TYPES; ++a_) {
        for (Type b_ = 0; b_ < COUNT_TYPES; ++b_) {
            printf("subtype %s %s %d\n", type_name(a_), type_name(b_), is_subtype_of(a_, b_));
        }
    }
    for (Err e = 0; e <= ERR_NULL_NATIVE; ++e) {
        printf("err %d %s\n", (int) e, err_as_cstr(e));
    }
    // Conversions on inputs where the C conversion is defined. f64 -> integer
    // is only sampled inside the target range (out of range is UB in C).
    const uint64_t us[] = {0, 1, 42, 0x7fffffffffffffffULL, 0x8000000000000000ULL, 0xffffffffffffffffULL};
    const int64_t is[] = {0, 1, -1, 42, INT64_MIN, INT64_MAX};
    const double fs[] = {0.0, 1.5, 2.9, 1e10, 123456789.75};
    const double fneg[] = {-1.5, -2.9, -1e10};
    for (Type_Repr from = TYPE_REPR_ANY; from <= TYPE_REPR_F64; ++from) {
        for (Type_Repr to = TYPE_REPR_ANY; to <= TYPE_REPR_F64; ++to) {
            if (from == TYPE_REPR_U64) {
                for (size_t i = 0; i < 6; ++i) {
                    printf("conv %s %s %016llx %016llx\n", repr_name(from), repr_name(to),
                           (unsigned long long) us[i],
                           (unsigned long long) convert_type_reprs(word_u64(us[i]), from, to).as_u64);
                }
            } else if (from == TYPE_REPR_I64) {
                for (size_t i = 0; i < 6; ++i) {
                    printf("conv %s %s %016llx %016llx\n", repr_name(from), repr_name(to),
                           (unsigned long long) is[i],
                           (unsigned long long) convert_type_reprs(word_i64(is[i]), from, to).as_u64);
                }
            } else if (from == TYPE_REPR_F64) {
                for (size_t i = 0; i < 5; ++i) {
                    Word w = word_f64(fs[i]);
                    printf("conv %s %s %016llx %016llx\n", repr_name(from), repr_name(to),
                           (unsigned long long) w.as_u64,
                           (unsigned long long) convert_type_reprs(w, from, to).as_u64);
                }
                if (to == TYPE_REPR_I64 || to == TYPE_REPR_ANY || to == TYPE_REPR_F64) {
                    for (size_t i = 0; i < 3; ++i) {
                        Word w = word_f64(fneg[i]);
                        printf("conv %s %s %016llx %016llx\n", repr_name(from), repr_name(to),
                               (unsigned long long) w.as_u64,
                               (unsigned long long) convert_type_reprs(w, from, to).as_u64);
                    }
                }
            } else {
                printf("conv %s %s %016llx %016llx\n", repr_name(from), repr_name(to), 5ULL,
                       (unsigned long long) convert_type_reprs(word_u64(5), from, to).as_u64);
            }
        }
    }
    return 0;
}
