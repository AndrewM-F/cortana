#include <mach/mach.h>
#include <stdint.h>

int cortana_macos_graphics_memory(int pid, uint64_t *bytes) {
    mach_port_t self = mach_task_self();
    mach_port_name_t target = MACH_PORT_NULL;
    kern_return_t result = task_name_for_pid(self, pid, &target);
    if (result != KERN_SUCCESS || !MACH_PORT_VALID(target)) {
        return 0;
    }

    task_vm_info_data_t info = {0};
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    result = task_info(target, TASK_VM_INFO, (task_info_t)&info, &count);
    mach_port_deallocate(self, target);
    if (result != KERN_SUCCESS || count < TASK_VM_INFO_REV3_COUNT ||
        info.ledger_tag_graphics_footprint < 0 || info.ledger_tag_graphics_nofootprint < 0) {
        return 0;
    }

    *bytes = (uint64_t)info.ledger_tag_graphics_footprint +
             (uint64_t)info.ledger_tag_graphics_nofootprint;
    return 1;
}
