//! Orchestration of the decompilation (port of the Java package `main`).

pub mod cancellation;
pub mod class_writer;
pub mod classes_processor;
pub mod classes_processor_impl;
pub mod collectors;
pub mod decompiler;
pub mod decompiler_context;
pub mod extern_;
pub mod fernflower;
pub mod parallel;
pub mod rels;
