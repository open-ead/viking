//! These macros are re-exported from [`viking`](../viking/index.html)
//! and should not be imported from here

/// Macro for `ui::print_step` that allows formatting
#[macro_export]
macro_rules! step {
    ($($arg:tt)*) => { viking::ui::print_step(&format!($($arg)*)) };
}

/// Macro for `ui::print_note` that allows formatting
#[macro_export]
macro_rules! note {
    ($($arg:tt)*) => { viking::ui::print_note(&format!($($arg)*)) };
}

/// Macro for `ui::print_warning` that allows formatting
#[macro_export]
macro_rules! warn_ {
    ($($arg:tt)*) => { viking::ui::print_warning(&format!($($arg)*)) };
}

/// Macro for `ui::print_error` that allows formatting
#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { viking::ui::print_error(&format!($($arg)*)) };
}

/// Macro for creating a `ui::Profiler`
#[macro_export]
macro_rules! profiler {
    ($($label:tt)*) => {
        viking::ui::Profiler::new(format!($($label)*))
    }
}

/// Macro for mapping accessor functions for inner fields that cannot
/// be exposed directly due to lifetime safety.
#[macro_export]
macro_rules! impl_accessors {
    // See ElfInfo for example
    ( #![lifetime = $life:lifetime] $(
        $( #[doc = $doc:literal] )*
        pub fn $func:ident() -> $retty:ty { $($imp:tt)* }
    )* ) => {
        $(
            $( #[doc = $doc] )*
            #[inline(always)]
            pub fn $func<$life>(&$life self) -> $retty { $crate::impl_accessors!(__continue1 self $func $($imp)*) }
        )*
    };
    (__continue1 $self:ident $func:ident ..) => { { $self.inner().$func } };
    (__continue1 $self:ident $func:ident &..) => { { &$self.inner().$func } };
}
