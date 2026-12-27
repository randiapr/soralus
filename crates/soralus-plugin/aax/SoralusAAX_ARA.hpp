/**
 * Optional Pro Tools AAX + ARA 2 helper header for Soralus.
 *
 * `soralus-plugin --features aax` exports all standard `truce_aax_*` symbols
 * (via published `truce-aax` 7.0.2) plus two ARA 2 C ABI symbols resolved via
 * `dlsym` / `GetProcAddress`:
 *   - `soralus_aax_ara_get_factory()` -> `const ARAFactory*`
 *   - `soralus_aax_ara_bind(doc_ref, known_roles, assigned_roles)` -> `const ARAPlugInExtensionInstance*`
 *
 * When building a Pro Tools AAX+ARA bundle with Avid's AAX SDK (`AAX_SDK_PATH`)
 * and Celemony's ARA SDK (`ARA_SDK_PATH`), include this header in the AAX C++
 * wrapper and forward `AAX_IACFARAPlugInEntryPoint` to these two exports.
 */

#ifndef SORALUS_AAX_ARA_HPP
#define SORALUS_AAX_ARA_HPP

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef const void* (*SoralusAaxAraGetFactoryFn)(void);
typedef const void* (*SoralusAaxAraBindFn)(
    void* document_controller_ref,
    uint32_t known_roles,
    uint32_t assigned_roles);

const void* soralus_aax_ara_get_factory(void);
const void* soralus_aax_ara_bind(
    void* document_controller_ref,
    uint32_t known_roles,
    uint32_t assigned_roles);

#ifdef __cplusplus
}
#endif

#endif /* SORALUS_AAX_ARA_HPP */
