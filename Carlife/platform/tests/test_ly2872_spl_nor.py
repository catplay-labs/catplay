"""Exercise the SPI read callback from the LY2872 patch without a U-Boot build."""
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
PATCH = ROOT / "boot/spl-nor/0002-ly2872-spl-nor.patch"

# Model the U-Boot accessors used by the board policy. The common FIT loader
# and libfdt themselves are outside this host test.
FIXTURE = r"""
#include <assert.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>
typedef uint32_t u32;
typedef unsigned long ulong;
struct spl_load_info { int unused; };
#define CONFIG_SYS_SPI_U_BOOT_OFFS 0x80000
#define CONFIG_SPL_SUNXI_LY2872_NOR 1
#define IS_ENABLED(x) (x)
#define log_err(...) ((void)0)
#define ARRAY_SIZE(a) (sizeof(a) / sizeof((a)[0]))
#define FIT_KERNEL_PROP "kernel"
#define FIT_FDT_PROP "fdt"
#define FIT_LOADABLE_PROP "loadables"
#define FIT_FIRMWARE_PROP "firmware"
#define FIT_LOAD_PROP "load"
#define FIT_OS_PROP "os"
#define FIT_IGNORE_PROP "uboot-ignore"
#define FIT_DATA_POSITION_PROP "data-position"

static int reads, invalid_tree;
static const char *extra;
static struct {
    const char *prop;
    u32 addr, size;
    int references, hash, embedded;
} nodes[] = {
    {"kernel", 0x41000000, 0x380000, 1, 1, 0},
    {"fdt", 0x43000000, 0x10000, 1, 1, 0},
    {"loadables", 0x43400000, 0xb80000, 1, 1, 0},
};
static int fit_conf_get_prop_node_index(const void *fit, int conf, const char *prop, int index)
{
    for (int i = 0; i < 3; ++i)
        if (!strcmp(nodes[i].prop, prop))
            return i;
    return -1;
}
static int fit_conf_get_prop_node_count(const void *fit, int conf, const char *prop)
{
    return nodes[fit_conf_get_prop_node_index(fit, conf, prop, 0)].references;
}
static const char *fdt_getprop(const void *fit, int node, const char *prop, int *len)
{
    return extra && !strcmp(extra, prop) ? extra : NULL;
}
static int fit_image_get_data_offset(const void *fit, int node, u32 *offset)
{
    *offset = 0;
    return nodes[node].embedded ? -ENOENT : 0;
}
static int fit_image_get_data_size(const void *fit, int node, u32 *size)
{
    *size = nodes[node].size;
    return 0;
}
#define fit_find_config_node(fit) 7
#define fdt_getprop_u32(fit, node, prop) (nodes[node].addr)
#define fdt_subnode_offset(fit, node, name) (nodes[node].hash ? 8 : -1)
#define fdt_check_full(buf, len) (invalid_tree)
#define spi0_read_data(buf, sector, count) (++reads)
"""

CASES = r"""
static ulong metadata(void)
{
    return spi_load_read(NULL, 0x80000, 0x400, (void *)0x42000000);
}
int main(void)
{
    assert(spi_load_read(NULL, 0x7ffff, 1, NULL) == 0);
    assert(spi_load_read(NULL, 0xefffff, 2, NULL) == 0);
    assert(spi_load_read(NULL, 0xf00000, 1, NULL) == 0);
    assert(spi_load_read(NULL, 0x90000, ~0UL, NULL) == 0);
    assert(reads == 0);
    assert(spi_load_read(NULL, 0xefffff, 1, NULL) == 1);
    assert(metadata() == 0x400);
    assert(reads == 2);

    invalid_tree = 1;
    assert(!metadata());
    assert(!spi_load_read(NULL, 0x90000, 0x8000, (void *)0x43000000));
    invalid_tree = 0;
    for (int i = 0; i < 3; i++) {
        nodes[i].addr++;
        assert(!metadata());
        nodes[i].addr--;
        nodes[i].hash = 0;
        assert(!metadata());
        nodes[i].hash = 1;
        nodes[i].embedded = 1;
        assert(!metadata());
        nodes[i].embedded = 0;
    }
    nodes[1].size++;
    assert(!metadata());
    nodes[1].size--;
    nodes[2].size++;
    assert(!metadata());
    nodes[2].size--;
    nodes[2].references = 0;
    assert(!metadata());
    nodes[2].references = 2;
    assert(!metadata());
    nodes[2].references = 1;
    extra = "firmware";
    assert(!metadata());
    extra = "uboot-ignore";
    assert(!metadata());
    extra = "os";
    assert(!metadata());
    extra = NULL;
    assert(metadata() == 0x400);
}
"""


class Ly2872SplNorTests(unittest.TestCase):
    def test_nor_and_fit_bounds(self):
        source = "\n".join(line[1:] for line in PATCH.read_text().splitlines()
                           if line.startswith((" ", "+")))
        start = source.index("#define LY2872_NOR_END")
        end = source.index("\n}", source.index("static ulong spi_load_read(", start)) + 2
        with tempfile.TemporaryDirectory(prefix="ly2872-nor-") as directory:
            binary = Path(directory) / "nor"
            subprocess.run(["cc", "-std=c11", "-Wall", "-Werror", "-x", "c",
                            "-", "-o", str(binary)], input=FIXTURE + source[start:end] + CASES,
                           text=True, check=True)
            subprocess.run([str(binary)], check=True)


if __name__ == "__main__":
    unittest.main()
