//! Библиотечный корень проекта esprust.
//!
//! Содержит вспомогательный макрос `mk_static!`, необходимый для продвижения
//! переменных до `'static` lifetime в async-задачах Embassy.

#![no_std]

/// Создаёт статически выделенную переменную, инициализированную в runtime.
///
/// Нужно для передачи данных в Embassy-задачи, которые требуют `'static`.
#[macro_export]
macro_rules! mk_static {
    ($t:ty, $val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}
