/* SPDX-License-Identifier: MIT OR Apache-2.0 */

#ifndef PNJ2K_H
#define PNJ2K_H

/* Generated from crates/pnj2k-capi by `cargo xtask header`; do not edit. */

#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

/**
 * The version of the ABI this library implements.
 *
 * It increases with every change that would break a program built against
 * an earlier header.
 */
#define PNJ2K_ABI_VERSION 1

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Returns the ABI version this library was built with.
 *
 * A program compares it with the `PNJ2K_ABI_VERSION` its header defines,
 * and refuses to use a library built for another.
 */
uint32_t pnj2k_abi_version(void);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* PNJ2K_H */
