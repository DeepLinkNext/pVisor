// SPDX-License-Identifier: MPL-2.0
// Linux x86-64: measure entry components outside the production syscall path.
#undef NDEBUG
#include <assert.h>
#include <fcntl.h>
#include <linux/kvm.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

extern const char cost_start[], cost_end[], cost_user[];
extern const char cost_min[], cost_gs[], cost_save[], cost_sample[], cost_redirect[];
extern const char cost_loop[], cost_call[], cost_load[], cost_syscall[];

enum { PAGE = 4096, RAM = 11 * PAGE, ITERATIONS = 131072 };

static uint64_t address(const char *label)
{
    return 0x5000 + (uintptr_t)label - (uintptr_t)cost_start;
}

static void msr(int cpu, uint32_t index, uint64_t data)
{
    struct {
        struct kvm_msrs header;
        struct kvm_msr_entry entry;
    } request = {.header.nmsrs = 1, .entry = {.index = index, .data = data}};
    assert(ioctl(cpu, KVM_SET_MSRS, &request) == 1);
}

static void store(char *ram, size_t offset, uint64_t value)
{
    memcpy(ram + offset, &value, sizeof(value));
}

int main(int argc, char **argv)
{
    assert(argc == 2);
    int kvm = open("/dev/kvm", O_RDWR | O_CLOEXEC);
    assert(kvm >= 0 && ioctl(kvm, KVM_GET_API_VERSION, 0) == KVM_API_VERSION);
    int vm = ioctl(kvm, KVM_CREATE_VM, 0);
    assert(vm >= 0);
    char *ram = mmap(NULL, RAM, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(ram != MAP_FAILED);
    struct kvm_userspace_memory_region region = {.memory_size = RAM, .userspace_addr = (uintptr_t)ram};
    assert(ioctl(vm, KVM_SET_USER_MEMORY_REGION, &region) == 0);
    int cpu = ioctl(vm, KVM_CREATE_VCPU, 0);
    assert(cpu >= 0);
    struct kvm_cpuid2 *cpuid = calloc(1, sizeof(*cpuid) + 256 * sizeof(struct kvm_cpuid_entry2));
    assert(cpuid);
    cpuid->nent = 256;
    assert(ioctl(kvm, KVM_GET_SUPPORTED_CPUID, cpuid) == 0);
    assert(ioctl(cpu, KVM_SET_CPUID2, cpuid) == 0);
    free(cpuid);
    int khz = ioctl(cpu, KVM_GET_TSC_KHZ, 0);
    assert(khz > 0);
    int len = ioctl(kvm, KVM_GET_VCPU_MMAP_SIZE, 0);
    assert(len >= (int)sizeof(struct kvm_run));
    struct kvm_run *run = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_SHARED, cpu, 0);
    assert(run != MAP_FAILED);

    // Four-level identity map. Pages 1-6 are supervisor only. User stack
    // and identity data are NX, code and identity data are read-only.
    const uint64_t nx = UINT64_C(1) << 63;
    for (int i = 1; i < 4; ++i)
        store(ram, i * PAGE, (i + 1) * PAGE + 7);
    for (int i = 1; i <= 10; ++i) {
        uint64_t flags = i < 7 ? (i == 5 ? 1 : 3) : (i == 7 ? 7 : 5);
        if (i != 5 && i != 8 && i != 10)
            flags |= nx;
        store(ram, 4 * PAGE + i * 8, i * PAGE + flags);
    }
    assert(address(cost_user) == 0x8000 && address(cost_end) <= 0x9000);
    memcpy(ram + 0x5000, cost_start, address(cost_end) - 0x5000);
    store(ram, 0x6014, 0x7000);
    store(ram, 0x601c, UINT64_C(0x400) << 48); // byte-swapped offset 4
    store(ram, 0x602c, 0xaf30);
    store(ram, 0x9004, 1234);
    FILE *stub = fopen(argv[1], "rb");
    assert(stub && fread(ram + 0xaf30, 1, 40, stub) == 40);
    fclose(stub);

    struct kvm_sregs s;
    assert(ioctl(cpu, KVM_GET_SREGS, &s) == 0);
    s.cr3 = PAGE;
    s.cr4 = 1 << 5; // PAE
    s.cr0 = 0x80010033; // paging, WP, protected mode
    s.efer = 0xd01; // NXE, LMA, LME, SCE
    s.cs = (struct kvm_segment){.selector = 0x23, .type = 11, .present = 1,
                                .limit = UINT32_MAX, .s = 1, .g = 1, .l = 1, .dpl = 3};
    s.ss = (struct kvm_segment){.selector = 0x1b, .type = 3, .present = 1,
                                .limit = UINT32_MAX, .s = 1, .g = 1, .db = 1, .dpl = 3};
    s.ds = s.es = s.fs = s.gs = s.ss;
    msr(cpu, 0xc0000081, (UINT64_C(0x10) << 48) | (UINT64_C(8) << 32)); // STAR
    msr(cpu, 0xc0000084, 0x47700); // FMASK
    msr(cpu, 0xc0000102, 0x6000); // KERNEL_GS_BASE

    const struct { const char *name, *user, *entry; } cases[] = {
        {"loop", cost_loop, cost_min}, {"A_call", cost_call, cost_min},
        {"B_load", cost_load, cost_min}, {"C_transition", cost_syscall, cost_min},
        {"D_swapgs", cost_syscall, cost_gs}, {"E_save", cost_syscall, cost_save},
        {"F_sample", cost_syscall, cost_sample},
        {"stackless_model", cost_syscall, cost_redirect},
    };
    const int count = sizeof(cases) / sizeof(cases[0]);
    for (int round = -1; round < 2 * count; ++round) {
        for (int i = 0; i < count; ++i) {
            int index = (i + round + count) % count;
            if (round >= count)
                index = count - 1 - index;
            // The preceding HLT exited in ring 0. Restore user CS/SS as well as RIP.
            assert(ioctl(cpu, KVM_SET_SREGS, &s) == 0);
            msr(cpu, 0xc0000082, address(cases[index].entry)); // LSTAR
            struct kvm_regs regs = {.rip = address(cases[index].user), .rsp = 0x8000,
                                    .rflags = 2, .r8 = ITERATIONS};
            assert(ioctl(cpu, KVM_SET_REGS, &regs) == 0);
            assert(ioctl(cpu, KVM_RUN, 0) == 0);
            assert(ioctl(cpu, KVM_GET_REGS, &regs) == 0);
            if (run->exit_reason != KVM_EXIT_HLT || regs.r8 || !regs.r10) {
                fprintf(stderr, "%s exit=%u rip=%llx remaining=%llu\n",
                        cases[index].name, run->exit_reason, regs.rip, regs.r8);
                return 1;
            }
            if (round >= 0)
                printf("%d %s %.4f\n", round, cases[index].name,
                       regs.r10 * 1e6 / khz / ITERATIONS);
        }
    }
}
