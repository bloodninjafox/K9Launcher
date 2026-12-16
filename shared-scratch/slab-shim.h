#include <stdint.h>

static uint64_t k9_slab_address(sl_u8 storage)
{
    return (uint64_t)(uintptr_t)storage.data;
}
