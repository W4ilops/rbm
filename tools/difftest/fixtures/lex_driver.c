// Dumps the line and token streams of a source file as the pinned linizer
// and tokenizer produce them. Built by difftest against the unmodified
// upstream sources; not part of upstream.
//
//   lex_driver lines FILE   one record per line
//   lex_driver all FILE     per line, also the tokens of its operand/body,
//                           peeking before every next
//   lex_driver expr TEXT    the tokens of one argument (location 0)
//   lex_driver dump TEXT    dump_expr of one parsed argument
#include <stdio.h>
#include <string.h>
#include "linizer.h"
#include "tokenizer.h"
#include "expr.h"

static void escaped(String_View sv)
{
    for (size_t i = 0; i < sv.count; ++i) {
        unsigned char c = (unsigned char) sv.data[i];
        if (c >= 0x20 && c < 0x7f && c != '\\') {
            putchar(c);
        } else {
            printf("\\x%02x", c);
        }
    }
}

static void span(const char *base, String_View sv)
{
    printf("%zu+%zu", (size_t) (sv.data - base), sv.count);
}

static void tokens(const char *base, String_View text, File_Location location)
{
    Tokenizer t = tokenizer_from_sv(text);
    Token token;
    while (tokenizer_peek(&t, NULL, location)) {
        tokenizer_peek(&t, &token, location);
        tokenizer_next(&t, &token, location);
        printf("T %s ", token_kind_name(token.kind));
        span(base, token.text);
        putchar(' ');
        escaped(token.text);
        putchar('\n');
        fflush(stdout);
    }
}

int main(int argc, char **argv)
{
    if (argc != 3) {
        return 2;
    }
    if (strcmp(argv[1], "expr") == 0) {
        tokens(argv[2], sv_from_cstr(argv[2]), (File_Location) {0});
        return 0;
    }
    if (strcmp(argv[1], "dump") == 0) {
        Arena expr_arena = {0};
        dump_expr(stdout, parse_expr_from_sv(&expr_arena, sv_from_cstr(argv[2]), (File_Location) {0}), 0);
        return 0;
    }
    Arena arena = {0};
    Linizer linizer = {0};
    if (!linizer_from_file(&linizer, &arena, sv_from_cstr(argv[2]))) {
        return 2;
    }
    const char *base = linizer.source.data;
    Line line;
    while (linizer_peek(&linizer, NULL)) {
        linizer_peek(&linizer, &line);
        linizer_next(&linizer, &line);
        const char *kind = line_kind_name(line.kind);
        printf("L %d %s ", line.location.line_number, kind);
        String_View rest = {0};
        switch (line.kind) {
        case LINE_KIND_INSTRUCTION:
            span(base, line.value.as_instruction.name);
            rest = line.value.as_instruction.operand;
            break;
        case LINE_KIND_LABEL:
            span(base, line.value.as_label.name);
            break;
        case LINE_KIND_DIRECTIVE:
            span(base, line.value.as_directive.name);
            rest = line.value.as_directive.body;
            break;
        }
        if (line.kind != LINE_KIND_LABEL) {
            putchar(' ');
            span(base, rest);
        }
        putchar('\n');
        fflush(stdout);
        if (strcmp(argv[1], "all") == 0 && line.kind != LINE_KIND_LABEL) {
            tokens(base, rest, line.location);
        }
    }
    return 0;
}
