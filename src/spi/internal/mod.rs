// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Private support types shared by local SPI adapters.

mod listing_options;
mod local_temp_owner;

pub(super) use listing_options::ListingOptions;
pub(super) use local_temp_owner::LocalTempOwner;
