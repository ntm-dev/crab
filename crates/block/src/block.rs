//! A Rust interface for Objective-C blocks.
//!
//! For more information on the specifics of the block implementation, see Clang's documentation:
//! <http://clang.llvm.org/docs/Block-ABI-Apple.html>
//!
//! New code should use `block2`. This only exists for the crates that have `block` in their API.
#![cfg(target_vendor = "apple")]

use std::{
    ffi::{c_int, c_ulong, c_void},
    marker::PhantomData,
    mem,
    ops::{Deref, DerefMut},
    ptr,
};

/// Only the address of the static below matters.
#[repr(C)]
struct Class {
    _private: [u8; 0],
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _NSConcreteStackBlock: Class;

    fn _Block_copy(block: *const c_void) -> *mut c_void;
    fn _Block_release(block: *const c_void);
}

/// Types that may be used as the arguments to an Objective-C block.
pub trait BlockArguments: Sized {
    /// Calls the given `Block` with self as the arguments.
    ///
    /// # Safety
    ///
    /// `block` must point to a valid `Block`, and this invokes foreign code whose safety the
    /// compiler cannot verify.
    unsafe fn call_block<R>(self, block: *mut Block<Self, R>) -> R;
}

/// An Objective-C block that takes arguments of `A` when called and returns a value of `R`.
#[repr(C)]
pub struct Block<A, R> {
    _base: PhantomData<BlockBase<A, R>>,
}

impl<A: BlockArguments, R> Block<A, R> {
    /// Call self with the given arguments.
    ///
    /// # Safety
    ///
    /// This invokes foreign code that the caller must verify doesn't violate any of Rust's safety
    /// rules. For example, if this block is shared with multiple references, the caller must
    /// ensure that calling it will not cause a data race.
    pub unsafe fn call(&self, arguments: A) -> R {
        unsafe { arguments.call_block(ptr::from_ref(self).cast_mut()) }
    }
}

// The fields that start with an underscore are there for the blocks runtime.
#[repr(C)]
struct BlockBase<A, R> {
    _isa: *const Class,
    _flags: c_int,
    _reserved: c_int,
    invoke: unsafe extern "C" fn(*mut Block<A, R>, ...) -> R,
}

/// A reference-counted Objective-C block.
pub struct RcBlock<A, R> {
    pointer: *mut Block<A, R>,
}

impl<A, R> RcBlock<A, R> {
    /// Construct an `RcBlock` for the given block without copying it.
    ///
    /// # Safety
    ///
    /// `pointer` must point to a valid `Block` and must have a +1 reference count, or it will be
    /// overreleased when the `RcBlock` is dropped.
    pub unsafe fn new(pointer: *mut Block<A, R>) -> Self {
        RcBlock { pointer }
    }

    /// Constructs an `RcBlock` by copying the given block.
    ///
    /// # Safety
    ///
    /// `pointer` must point to a valid `Block`.
    pub unsafe fn copy(pointer: *mut Block<A, R>) -> Self {
        RcBlock {
            pointer: unsafe { _Block_copy(pointer.cast()) }.cast(),
        }
    }
}

impl<A, R> Clone for RcBlock<A, R> {
    fn clone(&self) -> RcBlock<A, R> {
        unsafe { RcBlock::copy(self.pointer) }
    }
}

impl<A, R> Deref for RcBlock<A, R> {
    type Target = Block<A, R>;

    fn deref(&self) -> &Block<A, R> {
        unsafe { &*self.pointer }
    }
}

impl<A, R> Drop for RcBlock<A, R> {
    fn drop(&mut self) {
        unsafe { _Block_release(self.pointer.cast()) }
    }
}

/// Types that may be converted into a `ConcreteBlock`.
pub trait IntoConcreteBlock<A: BlockArguments>: Sized {
    /// The return type of the resulting `ConcreteBlock`.
    type Ret;

    /// Consumes self to create a `ConcreteBlock`.
    fn into_concrete_block(self) -> ConcreteBlock<A, Self::Ret, Self>;
}

macro_rules! impl_for_arguments {
    ($($argument:ident: $type:ident),*) => {
        impl<$($type),*> BlockArguments for ($($type,)*) {
            unsafe fn call_block<R>(self, block: *mut Block<Self, R>) -> R {
                let ($($argument,)*) = self;
                unsafe {
                    let invoke = mem::transmute::<
                        unsafe extern "C" fn(*mut Block<Self, R>, ...) -> R,
                        unsafe extern "C" fn(*mut Block<Self, R> $(, $type)*) -> R,
                    >((*block.cast::<BlockBase<Self, R>>()).invoke);
                    invoke(block $(, $argument)*)
                }
            }
        }

        impl<$($type,)* R, X> IntoConcreteBlock<($($type,)*)> for X
        where
            X: Fn($($type),*) -> R,
        {
            type Ret = R;

            fn into_concrete_block(self) -> ConcreteBlock<($($type,)*), R, X> {
                unsafe extern "C" fn invoke<$($type,)* R, X>(
                    block: *mut ConcreteBlock<($($type,)*), R, X>
                    $(, $argument: $type)*
                ) -> R
                where
                    X: Fn($($type),*) -> R,
                {
                    unsafe { ((*block).closure)($($argument),*) }
                }

                unsafe {
                    ConcreteBlock::with_invoke(
                        mem::transmute::<
                            unsafe extern "C" fn(
                                *mut ConcreteBlock<($($type,)*), R, X>
                                $(, $type)*
                            ) -> R,
                            unsafe extern "C" fn(*mut Block<($($type,)*), R>, ...) -> R,
                        >(invoke::<$($type,)* R, X>),
                        self,
                    )
                }
            }
        }
    };
}

impl_for_arguments!();
impl_for_arguments!(a: A);
impl_for_arguments!(a: A, b: B);
impl_for_arguments!(a: A, b: B, c: C);
impl_for_arguments!(a: A, b: B, c: C, d: D);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F, g: G);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H, i: I);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H, i: I, j: J);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H, i: I, j: J, k: K);
impl_for_arguments!(a: A, b: B, c: C, d: D, e: E, f: F, g: G, h: H, i: I, j: J, k: K, l: L);

/// An Objective-C block whose size is known at compile time and may be constructed on the stack.
///
/// Copy the block to the heap with `copy` before passing it to Objective-C: it is only meant to be
/// copied once, which Objective-C code doesn't know.
#[repr(C)]
pub struct ConcreteBlock<A, R, F> {
    base: BlockBase<A, R>,
    _descriptor: Box<BlockDescriptor<ConcreteBlock<A, R, F>>>,
    closure: F,
}

impl<A, R, F> ConcreteBlock<A, R, F>
where
    A: BlockArguments,
    F: IntoConcreteBlock<A, Ret = R>,
{
    /// Constructs a `ConcreteBlock` with the given closure. When the block is called, it will
    /// return the value that results from calling the closure.
    pub fn new(closure: F) -> Self {
        closure.into_concrete_block()
    }
}

impl<A, R, F> ConcreteBlock<A, R, F> {
    /// # Safety
    ///
    /// The invoke function must take a pointer to this type and then the arguments `A`.
    unsafe fn with_invoke(
        invoke: unsafe extern "C" fn(*mut Block<A, R>, ...) -> R,
        closure: F,
    ) -> Self {
        const BLOCK_HAS_COPY_DISPOSE: c_int = 1 << 25;

        ConcreteBlock {
            base: BlockBase {
                _isa: &raw const _NSConcreteStackBlock,
                _flags: BLOCK_HAS_COPY_DISPOSE,
                _reserved: 0,
                invoke,
            },
            _descriptor: Box::new(BlockDescriptor {
                _reserved: 0,
                _block_size: mem::size_of::<Self>() as c_ulong,
                _copy_helper: block_context_copy::<Self>,
                _dispose_helper: block_context_dispose::<Self>,
            }),
            closure,
        }
    }
}

impl<A, R, F: 'static> ConcreteBlock<A, R, F> {
    /// Copy self onto the heap as an `RcBlock`.
    pub fn copy(self) -> RcBlock<A, R> {
        // The runtime moves the block to the heap, where the dispose helper drops it.
        let mut block = mem::ManuallyDrop::new(self);
        unsafe { RcBlock::copy(ptr::from_mut(&mut *block).cast()) }
    }
}

impl<A, R, F: Clone> Clone for ConcreteBlock<A, R, F> {
    fn clone(&self) -> Self {
        unsafe { ConcreteBlock::with_invoke(self.base.invoke, self.closure.clone()) }
    }
}

impl<A, R, F> Deref for ConcreteBlock<A, R, F> {
    type Target = Block<A, R>;

    fn deref(&self) -> &Block<A, R> {
        unsafe { &*ptr::from_ref(self).cast() }
    }
}

impl<A, R, F> DerefMut for ConcreteBlock<A, R, F> {
    fn deref_mut(&mut self) -> &mut Block<A, R> {
        unsafe { &mut *ptr::from_mut(self).cast() }
    }
}

#[repr(C)]
struct BlockDescriptor<B> {
    _reserved: c_ulong,
    _block_size: c_ulong,
    _copy_helper: unsafe extern "C" fn(*mut B, *const B),
    _dispose_helper: unsafe extern "C" fn(*mut B),
}

unsafe extern "C" fn block_context_dispose<B>(block: *mut B) {
    unsafe { ptr::drop_in_place(block) }
}

// The runtime has already moved the bytes of the source.
unsafe extern "C" fn block_context_copy<B>(_destination: *mut B, _source: *const B) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn calls_a_block_on_the_stack() {
        let block = ConcreteBlock::new(|| 13);
        assert_eq!(unsafe { block.call(()) }, 13);

        let block = ConcreteBlock::new(|a: i32, b: f64| f64::from(a) + b);
        let cloned = block.clone();
        assert_eq!(unsafe { block.call((5, 0.5)) }, 5.5);
        assert_eq!(unsafe { cloned.call((6, 0.5)) }, 6.5);
    }

    #[test]
    fn a_copied_block_drops_its_closure_once() {
        let value = Rc::new(7);
        let block = ConcreteBlock::new({
            let value = value.clone();
            move |a: i32| a + *value
        });
        let copied = block.copy();
        let second = copied.clone();
        assert_eq!(Rc::strong_count(&value), 2);

        drop(copied);
        assert_eq!(unsafe { second.call((6,)) }, 13);
        assert_eq!(Rc::strong_count(&value), 2);

        drop(second);
        assert_eq!(Rc::strong_count(&value), 1);
    }
}
