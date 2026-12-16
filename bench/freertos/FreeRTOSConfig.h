/*
 * FreeRTOS configuration for the krust decoder benchmark: FreeRTOS-Kernel's
 * ARM_AARCH64 port, at EL1 (GUEST), on QEMU virt as `make qemu` sets it up
 * (GICv2, Cortex-A57). One core: FreeRTOS runs on CPU 0; CPU 1 stays off.
 */
#ifndef FREERTOS_CONFIG_H
#define FREERTOS_CONFIG_H

/* scheduling: preemptive, 1 kHz tick */
#define configUSE_PREEMPTION                     1
#define configUSE_TIME_SLICING                   1
#define configUSE_PORT_OPTIMISED_TASK_SELECTION  0
#define configTICK_RATE_HZ                       1000
#define configMAX_PRIORITIES                     8
#define configMINIMAL_STACK_SIZE                 512 /* words (8 bytes) */
#define configMAX_TASK_NAME_LEN                  16
#define configTICK_TYPE_WIDTH_IN_BITS            TICK_TYPE_WIDTH_64_BITS
#define configIDLE_SHOULD_YIELD                  1

/* memory: heap_4, for the two tasks (decoder and idle) */
#define configSUPPORT_DYNAMIC_ALLOCATION         1
#define configSUPPORT_STATIC_ALLOCATION          0
#define configTOTAL_HEAP_SIZE                    ( 128 * 1024 )

/* features not needed */
#define configUSE_IDLE_HOOK                      0
#define configUSE_TICK_HOOK                      0
#define configUSE_MUTEXES                        0
#define configUSE_RECURSIVE_MUTEXES              0
#define configUSE_COUNTING_SEMAPHORES            0
#define configUSE_TIMERS                         0
#define configUSE_CO_ROUTINES                    0
#define configUSE_TRACE_FACILITY                 0
#define configGENERATE_RUN_TIME_STATS            0
#define configCHECK_FOR_STACK_OVERFLOW           0
#define configUSE_TASK_NOTIFICATIONS             1
#define configQUEUE_REGISTRY_SIZE                0

/* the AArch64 port: GICv2 at QEMU virt's addresses, 32 priority levels;
 * tasks never use the FPU (C is built -mgeneral-regs-only, the decoder is
 * softfloat), so no FPU context is saved */
#define configUSE_TASK_FPU_SUPPORT                       1
#define configINTERRUPT_CONTROLLER_BASE_ADDRESS          0x08000000UL
#define configINTERRUPT_CONTROLLER_CPU_INTERFACE_OFFSET  0x00010000UL
#define configUNIQUE_INTERRUPT_PRIORITIES                32
#define configMAX_API_CALL_INTERRUPT_PRIORITY            18

#ifndef __ASSEMBLER__
void vSetupTickInterrupt( void );
void vClearTickInterrupt( void );
void vAssertCalled( const char * file, unsigned long line );
#endif
#define configSETUP_TICK_INTERRUPT()    vSetupTickInterrupt()
#define configCLEAR_TICK_INTERRUPT()    vClearTickInterrupt()

/* Assertions cost time in the tick interrupt (one checks the GIC's running
 * priority, an emulated device read under QEMU), so the benchmark build
 * leaves them out, like a production build. Build with -DFREERTOS_DEBUG
 * to turn them on. */
#ifdef FREERTOS_DEBUG
#define configASSERT( x )    if( !( x ) ) vAssertCalled( __FILE__, __LINE__ )
#endif

#define INCLUDE_vTaskDelay           0
#define INCLUDE_vTaskDelete          0
#define INCLUDE_vTaskSuspend         0
#define INCLUDE_xTaskGetSchedulerState 0

#endif /* FREERTOS_CONFIG_H */
