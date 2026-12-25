#![cfg_attr(not(feature = "std"), no_std)]

pub use pallet::*;

#[cfg(test)]
mod mock;

#[cfg(test)]
mod tests;

#[frame_support::pallet]
pub mod pallet {
	use frame_support::pallet_prelude::*;
	use frame_system::pallet_prelude::*;

	use frame_support::{
		inherent::Vec,
		sp_runtime::{
			traits::{CheckedAdd, CheckedSub, Saturating, Zero},
			ArithmeticError, SaturatedConversion,
		},
		traits::{Currency, ExistenceRequirement, ReservableCurrency},
		transactional,
	};

	const MAX_BIDS: u32 = 64;

	type AccountIdOf<T> = <T as frame_system::Config>::AccountId;
	type BalanceOf<T> = <<T as Config>::Currency as Currency<AccountIdOf<T>>>::Balance;
	type Key<T> = (AccountIdOf<T>, <T as frame_system::Config>::Index);

	// Configure the pallet by specifying the parameters and types on which it depends.
	#[pallet::config]
	pub trait Config: frame_system::Config {
		type Event: From<Event<Self>> + IsType<<Self as frame_system::Config>::Event>;
		type Currency: ReservableCurrency<Self::AccountId>;

		#[pallet::constant]
		type MinBounty: Get<BalanceOf<Self>>;
		#[pallet::constant]
		type MinDeposit: Get<BalanceOf<Self>>;
		#[pallet::constant]
		type MinBidRatio: Get<u8>;
		#[pallet::constant]
		type MaxDataSize: Get<u32>;
	}

	// Errors inform users that something went wrong.
	#[pallet::error]
	pub enum Error<T> {
		AuctionKeyNotFound,
		AuctionAlreadyExists,
		AuctionAssigned,
		AuctionNotAssigned,
		AuctionDisputed,
		AuctionNotDisputed,

		MinBountyRequired,
		MinDepositRequired,
		MinBidRatioRequired,
		MaxDataSizeExceeded,
		MaxBidsReached,

		TopBidRequired,
		OwnerRequired,
		OriginProhibited,
	}

	// Pallets use events to inform users when important changes are made.
	// https://docs.substrate.io/v3/runtime/events-and-errors
	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		Created { auction_key: Key<T>, bounty: BalanceOf<T>, terminal_block: T::BlockNumber },
		Extended { auction_key: Key<T>, bounty: BalanceOf<T>, terminal_block: T::BlockNumber },

		Bid { auction_key: Key<T>, bid_key: Key<T>, price: BalanceOf<T> },
		Retracted { auction_key: Key<T>, bid_key: Key<T>, price: BalanceOf<T> },

		Confirmed { auction_key: Key<T> },
		Cancelled { auction_key: Key<T> },

		Disputed { auction_key: Key<T> },
		Arbitrated { auction_key: Key<T>, fulfilled: bool },
	}

	// Pallets types to use in dispatchable interface.
	#[derive(Encode, Decode, TypeInfo)]
	#[scale_info(skip_type_params(T))]
	pub struct Auction<T: Config> {
		pub arbitrator: T::AccountId,
		pub bounty: BalanceOf<T>,
		pub deposit: BalanceOf<T>,
		pub initial_block: T::BlockNumber,
		pub terminal_block: T::BlockNumber,
		pub data: Vec<u8>,
		pub in_dispute: bool,
	}

	// The pallet's runtime storage items.
	// https://docs.substrate.io/v3/runtime/storage
	#[pallet::storage]
	#[pallet::getter(fn auctions)]
	pub(super) type Auctions<T: Config> =
		StorageMap<_, Twox64Concat, Key<T>, Auction<T>, OptionQuery>;

	#[pallet::storage]
	#[pallet::getter(fn bids)]
	pub(super) type Bids<T: Config> = StorageDoubleMap<
		_,
		Twox64Concat,
		Key<T>,
		Twox64Concat,
		Key<T>,
		(Key<T>, BalanceOf<T>),
		OptionQuery,
	>;

	// Dispatchable functions allows users to interact with the pallet and invoke state changes.
	// These functions materialize as "extrinsics", which are often compared to transactions.
	// Dispatchable functions must be annotated with a weight and must return a DispatchResult.
	#[pallet::call]
	impl<T: Config> Pallet<T> {
		#[pallet::weight(10_000 + T::DbWeight::get().reads_writes(1, 1))]
		pub fn create(
			origin: OriginFor<T>,
			arbitrator: T::AccountId,
			bounty: BalanceOf<T>,
			deposit: BalanceOf<T>,
			terminal_block: T::BlockNumber,
			data: Vec<u8>,
		) -> DispatchResult {
			// input checks
			let owner = ensure_signed(origin)?;
			ensure!(owner != arbitrator, Error::<T>::OriginProhibited);
			let initial_block = frame_system::Pallet::<T>::block_number();
			ensure!(bounty >= T::MinBounty::get(), Error::<T>::MinBountyRequired);
			ensure!(deposit >= T::MinDeposit::get(), Error::<T>::MinDepositRequired);
			ensure!(
				data.len() <= T::MaxDataSize::get().try_into().unwrap(),
				Error::<T>::MaxDataSizeExceeded
			);
			let total = bounty.checked_add(&deposit).ok_or(ArithmeticError::Overflow)?;

			// generate auction key
			let nonce = frame_system::Pallet::<T>::account_nonce(&owner);
			let auction_key = (owner, nonce);
			ensure!(!Auctions::<T>::contains_key(&auction_key), Error::<T>::AuctionAlreadyExists);

			// reserve balance for bounty and deposit
			T::Currency::reserve(&auction_key.0, total)?;

			// create and insert new auction
			let auction = Auction::<T> {
				arbitrator,
				bounty,
				deposit,
				initial_block,
				terminal_block,
				data,
				in_dispute: false,
			};
			Auctions::<T>::insert(&auction_key, auction);

			Self::deposit_event(Event::<T>::Created { auction_key, bounty, terminal_block });
			Ok(())
		}

		#[pallet::weight(10_000 + T::DbWeight::get().reads_writes(2, 1))]
		pub fn extend(
			origin: OriginFor<T>,
			auction_key: Key<T>,
			bounty: BalanceOf<T>,
			terminal_block: T::BlockNumber,
		) -> DispatchResult {
			let owner = ensure_signed(origin)?;
			let mut auction =
				Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			// only owner of auction can extend
			ensure!(owner == auction_key.0, Error::<T>::OwnerRequired);
			// ensure auction is not assigned
			if let Some((_, price)) = Bids::<T>::get(&auction_key, Key::<T>::default()) {
				ensure!(!auction.is_assigned(price), Error::<T>::AuctionAssigned);
			}
			// bounty must be higher than previous by MinBounty amount
			let min_bounty =
				auction.bounty.checked_add(&T::MinBounty::get()).ok_or(ArithmeticError::Overflow)?;
			ensure!(bounty >= min_bounty, Error::<T>::MinBountyRequired);
			// reserve the difference in bounty
			let bounty_diff =
				bounty.checked_sub(&auction.bounty).ok_or(ArithmeticError::Underflow)?;
			T::Currency::reserve(&owner, bounty_diff)?;
			// update auction
			auction.bounty = bounty;
			auction.terminal_block = terminal_block;
			Auctions::<T>::insert(&auction_key, auction);

			Self::deposit_event(Event::<T>::Extended { auction_key, bounty, terminal_block });
			Ok(())
		}

		#[pallet::weight(10_000 + T::DbWeight::get().reads_writes(2, 2))]
		pub fn bid(
			origin: OriginFor<T>,
			auction_key: Key<T>,
			price: BalanceOf<T>,
		) -> DispatchResult {
			// input checks
			let bidder = ensure_signed(origin)?;
			let auction = Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			ensure!(bidder != auction_key.0, Error::<T>::OriginProhibited);
			ensure!(bidder != auction.arbitrator, Error::<T>::OriginProhibited);
			// check if there is a previous bid
			let prev_key = match Bids::<T>::get(&auction_key, Key::<T>::default()) {
				Some((prev_key, prev_price)) => {
					// ensure auction is not assigned
					ensure!(!auction.is_assigned(prev_price), Error::<T>::AuctionAssigned);
					// ensure bid stack stays bounded
					ensure!(prev_key.1 < MAX_BIDS.into(), Error::<T>::MaxBidsReached);
					// ensure new bid is lower than prev bid without overflowing multiplication
					let denom: BalanceOf<T> = 255u8.into();
					let ratio: BalanceOf<T> = T::MinBidRatio::get().into();
					let q = prev_price / denom;
					let rem = prev_price % denom;
					let scaled_rem = rem.saturating_mul(ratio);
					let lhs_q = q.saturating_mul(ratio).saturating_add(scaled_rem / denom);
					let lhs_r = scaled_rem % denom;
					let valid_bid = price < prev_price &&
						if lhs_r.is_zero() { lhs_q > price } else { lhs_q >= price };
					ensure!(valid_bid, Error::<T>::MinBidRatioRequired);
					prev_key
				},
				_ => Key::<T>::default(),
			};
			// only update reserves when the top bidder changes, and reserve before unreserving
			if prev_key == Key::<T>::default() {
				T::Currency::reserve(&bidder, auction.deposit)?;
			} else if bidder != prev_key.0 {
				T::Currency::reserve(&bidder, auction.deposit)?;
				T::Currency::unreserve(&prev_key.0, auction.deposit);
			}
			// insert new bid
			let bid_key = (bidder, prev_key.1.saturating_add(1u8.into()));
			Bids::<T>::insert(&auction_key, &bid_key, (prev_key, price));
			Bids::<T>::insert(&auction_key, Key::<T>::default(), (bid_key.clone(), price));

			Self::deposit_event(Event::<T>::Bid { auction_key, bid_key, price });
			Ok(())
		}

		#[pallet::weight(
			10_000 + T::DbWeight::get().reads_writes(
				2 + u64::from(MAX_BIDS) * 2,
				2 + u64::from(MAX_BIDS),
			)
		)]
		#[transactional]
		pub fn retract(origin: OriginFor<T>, auction_key: Key<T>) -> DispatchResult {
			let bidder = ensure_signed(origin)?;
			// fetch auction and previous bid
			let mut auction =
				Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			let (mut top_key, top_price) = Bids::<T>::get(&auction_key, Key::<T>::default())
				.ok_or(Error::<T>::TopBidRequired)?;
			// only the top bid can be retracted
			ensure!(bidder == top_key.0, Error::<T>::TopBidRequired);
			// bidder loses deposit to owner if auction is assigned
			T::Currency::unreserve(&bidder, auction.deposit);
			if auction.is_assigned(top_price) {
				T::Currency::transfer(
					&bidder,
					&auction_key.0,
					auction.deposit,
					ExistenceRequirement::AllowDeath,
				)?;
			}

			let mut remaining = MAX_BIDS;
			let (bid_key, price) = loop {
				// remove top bid
				let (prev_key, _) =
					Bids::<T>::take(&auction_key, &top_key).ok_or(Error::<T>::TopBidRequired)?;
				remaining = remaining.saturating_sub(1);
				// if there is no previous bid, reset bid sentinel
				if prev_key == Key::<T>::default() {
					Bids::<T>::remove(&auction_key, Key::<T>::default());
					break (prev_key, auction.bounty)
				}
				// use previous bid as top bid if funds can be reserved
				else if T::Currency::reserve(&prev_key.0, auction.deposit).is_ok() {
					let (_, prev_price) = Bids::<T>::get(&auction_key, &prev_key)
						.ok_or(Error::<T>::TopBidRequired)?;
					Bids::<T>::insert(
						&auction_key,
						Key::<T>::default(),
						(prev_key.clone(), prev_price),
					);
					break (prev_key, prev_price)
				}
				// stop after bounded iterations even on pre-existing deep stacks
				if remaining == 0 {
					Bids::<T>::remove(&auction_key, Key::<T>::default());
					Bids::<T>::remove_prefix(&auction_key, Some(MAX_BIDS.saturating_add(1)));
					break (Key::<T>::default(), auction.bounty)
				}
				// otherwise continue down the stack
				top_key = prev_key;
			};
			// clear dispute after disputed bid assignment is retracted
			if auction.in_dispute {
				auction.in_dispute = false;
				Auctions::<T>::insert(&auction_key, auction);
			}
			Self::deposit_event(Event::<T>::Retracted { auction_key, bid_key, price });
			Ok(())
		}

		#[pallet::weight(
			10_000 + T::DbWeight::get().reads_writes(
				2 + u64::from(MAX_BIDS),
				2 + u64::from(MAX_BIDS),
			)
		)]
		#[transactional]
		pub fn confirm(origin: OriginFor<T>, auction_key: Key<T>) -> DispatchResult {
			let owner = ensure_signed(origin)?;
			// fetch auction
			let auction = Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			// only owner of auction can confirm
			ensure!(owner == auction_key.0, Error::<T>::OwnerRequired);
			// fetch to bid
			let ((bidder, _), price) = Bids::<T>::get(&auction_key, Key::<T>::default())
				.ok_or(Error::<T>::AuctionNotAssigned)?;
			// only assigned auctions can be confirmed
			ensure!(auction.is_assigned(price), Error::<T>::AuctionNotAssigned);
			let owner_reserved =
				auction.deposit.checked_add(&auction.bounty).ok_or(ArithmeticError::Overflow)?;
			// unreserve deposits of bidder and owner
			T::Currency::unreserve(&bidder, auction.deposit);
			T::Currency::unreserve(&owner, owner_reserved);
			// owner pays bidder the agreed price
			T::Currency::transfer(&owner, &bidder, price, ExistenceRequirement::AllowDeath)?;
			// delete auction from storage
			Bids::<T>::remove_prefix(&auction_key, Some(MAX_BIDS.saturating_add(1)));
			Auctions::<T>::remove(&auction_key);
			Self::deposit_event(Event::<T>::Confirmed { auction_key });
			Ok(())
		}

		#[pallet::weight(
			10_000 + T::DbWeight::get().reads_writes(
				2 + u64::from(MAX_BIDS),
				2 + u64::from(MAX_BIDS),
			)
		)]
		#[transactional]
		pub fn cancel(origin: OriginFor<T>, auction_key: Key<T>) -> DispatchResult {
			let owner = ensure_signed(origin)?;
			// fetch auction and top bid
			let auction = Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			// only owner of auction can cancel
			ensure!(owner == auction_key.0, Error::<T>::OwnerRequired);
			let owner_reserved =
				auction.deposit.checked_add(&auction.bounty).ok_or(ArithmeticError::Overflow)?;
			if let Some(((bidder, _), price)) = Bids::<T>::get(&auction_key, Key::<T>::default()) {
				// only unassigned auctions can be cancelled
				ensure!(!auction.is_assigned(price), Error::<T>::AuctionAssigned);
				// unreserve deposits of bidder and owner
				T::Currency::unreserve(&bidder, auction.deposit);
				T::Currency::unreserve(&owner, owner_reserved);
				// owner pays bidder the deposit if bid is within range of bounty
				if price <= auction.bounty {
					T::Currency::transfer(
						&owner,
						&bidder,
						auction.deposit,
						ExistenceRequirement::AllowDeath,
					)?;
				}
			} else {
				// unreserve deposits of owner
				T::Currency::unreserve(&owner, owner_reserved);
			}
			// delete auction from storage
			Bids::<T>::remove_prefix(&auction_key, Some(MAX_BIDS.saturating_add(1)));
			Auctions::<T>::remove(&auction_key);
			Self::deposit_event(Event::<T>::Cancelled { auction_key });
			Ok(())
		}

		#[pallet::weight(10_000 + T::DbWeight::get().reads_writes(1,1))]
		pub fn dispute(origin: OriginFor<T>, auction_key: Key<T>) -> DispatchResult {
			let origin = ensure_signed(origin)?;
			// fetch auction
			let mut auction =
				Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			// auction is already in dispute
			ensure!(!auction.in_dispute, Error::<T>::AuctionDisputed);
			// fetch top bid
			let ((bidder, _), price) = Bids::<T>::get(&auction_key, Key::<T>::default())
				.ok_or(Error::<T>::AuctionNotAssigned)?;
			// only owner or bidder can dispute
			ensure!(origin == bidder || origin == auction_key.0, Error::<T>::OriginProhibited);
			// only assigned auctions can be disputed
			ensure!(auction.is_assigned(price), Error::<T>::AuctionNotAssigned);
			auction.in_dispute = true;
			Auctions::<T>::insert(&auction_key, auction);
			Self::deposit_event(Event::<T>::Disputed { auction_key });
			Ok(())
		}

		#[pallet::weight(
			10_000 + T::DbWeight::get().reads_writes(
				2 + u64::from(MAX_BIDS),
				2 + u64::from(MAX_BIDS),
			)
		)]
		#[transactional]
		pub fn arbitrate(
			origin: OriginFor<T>,
			auction_key: Key<T>,
			fulfilled: bool,
		) -> DispatchResult {
			let arbitrator = ensure_signed(origin)?;
			let auction = Auctions::<T>::get(&auction_key).ok_or(Error::<T>::AuctionKeyNotFound)?;
			// only the arbitrator is allowed
			ensure!(arbitrator == auction.arbitrator, Error::<T>::OriginProhibited);
			// auction must be in dispute
			ensure!(auction.in_dispute, Error::<T>::AuctionNotDisputed);
			// fetch bidder
			let ((bidder, _), price) =
				Bids::<T>::get(&auction_key, Key::<T>::default()).ok_or(Error::<T>::TopBidRequired)?;
			let owner_reserved =
				auction.deposit.checked_add(&auction.bounty).ok_or(ArithmeticError::Overflow)?;
			// unreserve funds
			T::Currency::unreserve(&auction_key.0, owner_reserved);
			T::Currency::unreserve(&bidder, auction.deposit);
			// pay bidder if task is fulfilled
			let loser = if fulfilled {
				T::Currency::transfer(
					&auction_key.0,
					&bidder,
					price,
					ExistenceRequirement::AllowDeath,
				)?;
				&auction_key.0
			} else {
				&bidder
			};
			// losing side pays arbitrator their deposit
			T::Currency::transfer(
				loser,
				&arbitrator,
				auction.deposit,
				ExistenceRequirement::AllowDeath,
			)?;
			// delete auction from storage
			Bids::<T>::remove_prefix(&auction_key, Some(MAX_BIDS.saturating_add(1)));
			Auctions::<T>::remove(&auction_key);
			Self::deposit_event(Event::<T>::Arbitrated { auction_key, fulfilled });
			Ok(())
		}
	}

	// helper functions
	impl<T: Config> Auction<T> {
		pub fn get_base_price(&self) -> BalanceOf<T> {
			let now = frame_system::Pallet::<T>::block_number();
			if now < self.terminal_block {
				let elapsed = now.saturating_sub(self.initial_block).saturated_into::<u32>();
				let duration =
					self.terminal_block.saturating_sub(self.initial_block).saturated_into::<u32>();
				if duration == 0 {
					return self.bounty
				}
				let elapsed_bal: BalanceOf<T> = elapsed.into();
				let duration_bal: BalanceOf<T> = duration.into();
				let q = self.bounty / duration_bal;
				let r = self.bounty % duration_bal;
				let frac: BalanceOf<T> = ((u128::from(r.saturated_into::<u32>()) *
					u128::from(elapsed) /
					u128::from(duration)) as u32)
					.into();
				q.saturating_mul(elapsed_bal).saturating_add(frac)
			} else {
				self.bounty
			}
		}

		pub fn is_assigned(&self, top_bid: BalanceOf<T>) -> bool {
			top_bid <= self.get_base_price()
		}
	}

	#[pallet::pallet]
	#[pallet::generate_store(pub(super) trait Store)]
	pub struct Pallet<T>(_);
}
