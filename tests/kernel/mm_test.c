#include "../../src/kernel/mm.h"

#include <stdio.h>
#include <string.h>

#define CHECK(condition, message) \
    do { \
        if (!(condition)) { \
            fprintf(stderr, "FAIL: %s\n", message); \
            return 1; \
        } \
    } while (0)

struct file_source {
    uint8_t data[4096];
};

static int read_page(void *opaque, uint64_t offset, uint8_t *page)
{
    struct file_source *source = opaque;
    if (offset >= sizeof(source->data)) {
        return -1;
    }
    memcpy(page, source->data + offset, 4096);
    return 0;
}

int main(void)
{
    struct file_source source;
    memset(source.data, 0x3c, sizeof(source.data));
    struct loos_mm_section section;
    CHECK(loos_mm_section_init(&section, sizeof(source.data),
                               LOOS_MM_READ | LOOS_MM_WRITE, true,
                               read_page, &source) == LOOS_MM_OK,
          "section init");
    struct loos_mm_page pages[1];
    struct loos_mm_view view;
    CHECK(loos_mm_map_view(&view, &section, UINT64_C(0x400000), 4096,
                           LOOS_MM_READ | LOOS_MM_WRITE, pages,
                           sizeof(pages)) == LOOS_MM_OK,
          "view map");
    uint8_t *page = NULL;
    CHECK(loos_mm_fault(&view, UINT64_C(0x400123), false, &page) == LOOS_MM_OK &&
              page[0] == 0x3c,
          "demand fault");
    page[0] = 0x7a;
    CHECK(loos_mm_fault(&view, UINT64_C(0x400000), true, &page) == LOOS_MM_OK &&
              page[0] == 0x7a,
           "writable fault");
    loos_mm_unmap_view(&view);

    struct loos_mm_section executable;
    CHECK(loos_mm_section_init(&executable, 4096,
                               LOOS_MM_READ | LOOS_MM_EXECUTE, false, NULL,
                               NULL) == LOOS_MM_OK,
          "executable section init");
    struct loos_mm_page executable_page;
    CHECK(loos_mm_map_view(&view, &executable, UINT64_C(0x500000), 4096,
                           LOOS_MM_READ | LOOS_MM_EXECUTE, &executable_page,
                           sizeof(executable_page)) == LOOS_MM_OK,
          "executable view map");
    CHECK(loos_mm_fault(&view, UINT64_C(0x500000), true, &page) ==
              LOOS_MM_EACCES,
          "read-only executable mapping rejects writes");
    loos_mm_unmap_view(&view);

    CHECK(loos_mm_section_init(&executable, 4096,
                               LOOS_MM_READ | LOOS_MM_WRITE |
                                   LOOS_MM_EXECUTE,
                               false, NULL, NULL) == LOOS_MM_EINVAL,
          "reject writable executable section");
    CHECK(loos_mm_section_init(&executable, UINT64_MAX,
                               LOOS_MM_READ, false, NULL, NULL) ==
              LOOS_MM_OK,
          "accept maximally sized section");
    CHECK(loos_mm_map_view(&view, &executable, UINT64_C(0x600000), UINT64_MAX,
                           LOOS_MM_READ, &executable_page,
                           sizeof(executable_page)) == LOOS_MM_EINVAL,
          "reject overflowing view size");

    /* COW clone of a read-only view must not gain write access (regression:
     * clone used to mark every present page copy_on_write, and the write
     * fault on a COW page granted LOOS_MM_WRITE regardless of the view's
     * original protection). */
    struct loos_mm_section ro_section;
    CHECK(loos_mm_section_init(&ro_section, 4096, LOOS_MM_READ, false, NULL, NULL) == LOOS_MM_OK,
          "read-only section init");
    struct loos_mm_page ro_pages[1], ro_child_pages[1];
    struct loos_mm_view ro_view, ro_child;
    CHECK(loos_mm_map_view(&ro_view, &ro_section, UINT64_C(0x700000), 4096,
                           LOOS_MM_READ, ro_pages, sizeof(ro_pages)) == LOOS_MM_OK,
          "read-only view map");
    CHECK(loos_mm_fault(&ro_view, UINT64_C(0x700000), false, &page) == LOOS_MM_OK,
          "read-only page faults in");
    CHECK(loos_mm_clone_cow(&ro_child, &ro_view, ro_child_pages,
                            sizeof(ro_child_pages)) == LOOS_MM_OK,
          "clone read-only view");
    CHECK(loos_mm_fault(&ro_child, UINT64_C(0x700000), true, &page) == LOOS_MM_EACCES,
          "COW clone of read-only page rejects writes");
    CHECK(loos_mm_fault(&ro_view, UINT64_C(0x700000), true, &page) == LOOS_MM_EACCES,
          "parent of read-only clone still rejects writes");
    loos_mm_unmap_view(&ro_child);
    loos_mm_unmap_view(&ro_view);

    /* COW clone of a writable view still copies on write, parent untouched. */
    struct loos_mm_section rw_section;
    struct loos_mm_page rw_pages[1], rw_child_pages[1];
    struct loos_mm_view rw_view, rw_child;
    CHECK(loos_mm_section_init(&rw_section, 4096, LOOS_MM_READ | LOOS_MM_WRITE,
                               false, NULL, NULL) == LOOS_MM_OK,
          "writable section init");
    CHECK(loos_mm_map_view(&rw_view, &rw_section, UINT64_C(0x800000), 4096,
                           LOOS_MM_READ | LOOS_MM_WRITE, rw_pages,
                           sizeof(rw_pages)) == LOOS_MM_OK,
          "writable view map");
    CHECK(loos_mm_fault(&rw_view, UINT64_C(0x800000), true, &page) == LOOS_MM_OK,
          "writable page faults in");
    page[0] = 0x41;
    CHECK(loos_mm_clone_cow(&rw_child, &rw_view, rw_child_pages,
                            sizeof(rw_child_pages)) == LOOS_MM_OK,
          "clone writable view");
    CHECK(loos_mm_fault(&rw_child, UINT64_C(0x800000), true, &page) == LOOS_MM_OK &&
              page[0] == 0x41,
          "child COW write sees shared data");
    page[0] = 0x42;
    uint8_t *parent_page = NULL;
    CHECK(loos_mm_fault(&rw_view, UINT64_C(0x800000), false, &parent_page) == LOOS_MM_OK &&
              parent_page[0] == 0x41,
          "parent untouched by child COW write");
    loos_mm_unmap_view(&rw_child);
    loos_mm_unmap_view(&rw_view);

    /* A read fault on an execute-only page is an access violation. */
    struct loos_mm_section x_section;
    struct loos_mm_page x_page;
    struct loos_mm_view x_view;
    CHECK(loos_mm_section_init(&x_section, 4096, LOOS_MM_EXECUTE, false, NULL, NULL) == LOOS_MM_OK,
          "execute-only section init");
    CHECK(loos_mm_map_view(&x_view, &x_section, UINT64_C(0x900000), 4096,
                           LOOS_MM_EXECUTE, &x_page, sizeof(x_page)) == LOOS_MM_OK,
          "execute-only view map");
    CHECK(loos_mm_fault(&x_view, UINT64_C(0x900000), false, &page) == LOOS_MM_EACCES,
          "read fault on execute-only page rejected");
    loos_mm_unmap_view(&x_view);

    /* Base near the top of the address space: base+size must not wrap. */
    CHECK(loos_mm_section_init(&executable, UINT64_MAX, LOOS_MM_READ, false, NULL, NULL) == LOOS_MM_OK,
          "huge section reinit");
    CHECK(loos_mm_map_view(&view, &executable, UINT64_C(0xffffffffffff0000),
                           UINT64_C(0x20000), LOOS_MM_READ,
                           &executable_page, sizeof(executable_page)) == LOOS_MM_EINVAL,
          "reject view whose base+size wraps");

    /* Empty / half-initialised views are rejected, not dereferenced. */
    struct loos_mm_view empty;
    memset(&empty, 0, sizeof(empty));
    struct loos_mm_page empty_child_pages[1];
    struct loos_mm_view empty_child;
    CHECK(loos_mm_clone_cow(&empty_child, &empty, empty_child_pages,
                            sizeof(empty_child_pages)) == LOOS_MM_EINVAL,
          "clone of empty view rejected");
    struct loos_mm_view bare;
    memset(&bare, 0, sizeof(bare));
    bare.base = UINT64_C(0x400000);
    bare.size = 4096;
    CHECK(loos_mm_fault(&bare, UINT64_C(0x400000), false, &page) == LOOS_MM_EFAULT,
          "fault on page-less view rejected");
    return 0;
}
