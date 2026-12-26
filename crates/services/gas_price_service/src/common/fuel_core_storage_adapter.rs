use crate::{
    common::{
        fuel_core_storage_adapter::storage::{
            GasPriceColumn,
            GasPriceMetadata,
            RecordedHeights,
        },
        updater_metadata::UpdaterMetadata,
        utils::{
            BlockInfo,
            Error as GasPriceError,
            Result as GasPriceResult,
        },
    },
    ports::{
        GasPriceServiceAtomicStorage,
        GetLatestRecordedHeight,
        GetMetadataStorage,
        SetLatestRecordedHeight,
        SetMetadataStorage,
    },
};
use anyhow::anyhow;
use core::cmp::min;
use fuel_core_storage::{
    Error as StorageError,
    StorageAsMut,
    StorageAsRef,
    StorageInspect,
    blueprint::BlueprintCodec,
    codec::{
        Encode,
        Encoder,
    },
    kv_store::KeyValueInspect,
    structured_storage::TableWithBlueprint,
    tables::FuelBlocks,
    transactional::{
        Modifiable,
        StorageTransaction,
        WriteTransaction,
    },
};
use fuel_core_types::{
    blockchain::{
        block::Block,
        header::ConsensusParametersVersion,
    },
    fuel_merkle::storage::StorageMutate,
    fuel_tx::{
        Transaction,
        field::{
            MintAmount,
            MintGasPrice,
        },
    },
    fuel_types::BlockHeight,
};

#[cfg(test)]
mod metadata_tests;

#[cfg(test)]
mod block_tests;

pub mod storage;

impl<Storage> SetMetadataStorage for Storage
where
    Storage: Send + Sync + Modifiable,
    for<'a> StorageTransaction<&'a mut Storage>:
        StorageMutate<GasPriceMetadata, Error = StorageError>,
{
    fn set_metadata(&mut self, metadata: &UpdaterMetadata) -> GasPriceResult<()> {
        let block_height = metadata.l2_block_height();
        let mut tx = self.write_transaction();
        tx.storage_as_mut::<GasPriceMetadata>()
            .insert(&block_height, metadata)
            .and_then(|_| tx.commit())
            .map_err(|err| GasPriceError::CouldNotSetMetadata {
                block_height,
                source_error: err.into(),
            })?;
        Ok(())
    }
}

impl<Storage> GetMetadataStorage for Storage
where
    Storage: Send + Sync,
    Storage: StorageInspect<GasPriceMetadata, Error = StorageError>,
{
    fn get_metadata(
        &self,
        block_height: &BlockHeight,
    ) -> GasPriceResult<Option<UpdaterMetadata>> {
        let metadata = self
            .storage::<GasPriceMetadata>()
            .get(block_height)
            .map_err(|err| GasPriceError::CouldNotFetchMetadata {
                source_error: err.into(),
            })?;
        Ok(metadata.map(std::borrow::Cow::into_owned))
    }
}

impl<Storage> GetLatestRecordedHeight for Storage
where
    Storage: Send + Sync,
    Storage: StorageInspect<RecordedHeights, Error = StorageError>,
{
    fn get_recorded_height(&self) -> GasPriceResult<Option<BlockHeight>> {
        const KEY: &() = &();
        let recorded_height = self
            .storage::<RecordedHeights>()
            .get(KEY)
            .map_err(|err| GasPriceError::CouldNotFetchRecordedHeight(err.into()))?
            .map(|no| *no);
        Ok(recorded_height)
    }
}

impl<Storage> GasPriceServiceAtomicStorage for Storage
where
    Storage: GetMetadataStorage
        + GetLatestRecordedHeight
        + KeyValueInspect<Column = GasPriceColumn>
        + Modifiable
        + Send
        + Sync
        + 'static,
{
    type Transaction<'a>
        = StorageTransaction<&'a mut Storage>
    where
        Self: 'a;

    fn begin_transaction(&mut self) -> GasPriceResult<Self::Transaction<'_>> {
        let tx = self.write_transaction();
        Ok(tx)
    }

    fn commit_transaction(transaction: Self::Transaction<'_>) -> GasPriceResult<()> {
        transaction
            .commit()
            .map_err(|err| GasPriceError::CouldNotCommit(err.into()))?;
        Ok(())
    }
}

impl<Storage> SetLatestRecordedHeight for Storage
where
    Storage: Send + Sync + StorageMutate<RecordedHeights, Error = StorageError>,
{
    fn set_recorded_height(
        &mut self,
        recorded_height: BlockHeight,
    ) -> GasPriceResult<()> {
        const KEY: &() = &();
        self.storage_as_mut::<RecordedHeights>()
            .insert(KEY, &recorded_height)
            .map_err(|err| GasPriceError::CouldNotSetRecordedHeight(err.into()))?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GasPriceSettings {
    pub gas_price_factor: u64,
    pub block_gas_limit: u64,
}

pub trait GasPriceSettingsProvider: Send + Sync + Clone {
    fn settings(
        &self,
        param_version: &ConsensusParametersVersion,
    ) -> GasPriceResult<GasPriceSettings>;
}

pub fn get_block_info(
    block: &Block<Transaction>,
    gas_price_factor: u64,
    block_gas_limit: u64,
) -> GasPriceResult<BlockInfo> {
    let (fee, gas_price) = mint_values(block)?;
    let used_gas = block_used_gas(fee, gas_price, gas_price_factor, block_gas_limit);
    let info = BlockInfo::Block {
        height: (*block.header().height()).into(),
        gas_used: used_gas,
        block_gas_capacity: block_gas_limit,
        block_bytes: block_bytes(block),
        block_fees: fee,
        gas_price,
    };
    Ok(info)
}

pub(crate) fn mint_values(block: &Block<Transaction>) -> GasPriceResult<(u64, u64)> {
    let mut mints = block
        .transactions()
        .iter()
        .rev()
        .map_while(Transaction::as_mint);
    let base = mints.next().ok_or(GasPriceError::CouldNotFetchL2Block {
        source_error: anyhow!("Block has no mint transaction"),
    })?;
    let price = *base.gas_price();
    let fees = mints.fold(*base.mint_amount(), |total, mint| {
        total.saturating_add(fuel_core_types::services::executor::non_base_fee_value(
            *mint.mint_amount(),
            *mint.gas_price(),
            price,
        ))
    });
    Ok((fees, price))
}

type BlockCodec = <<FuelBlocks as TableWithBlueprint>::Blueprint as BlueprintCodec<
    FuelBlocks,
>>::ValueCodec;

pub(crate) fn block_bytes(block: &Block<Transaction>) -> u64 {
    // Use the block table's codec, but account for the full block rather than its compressed form.
    BlockCodec::encode(block).as_bytes().len() as u64
}

fn block_used_gas(
    fee: u64,
    gas_price: u64,
    gas_price_factor: u64,
    max_used_gas: u64,
) -> u64 {
    let scaled_fee = u128::from(fee).saturating_mul(u128::from(gas_price_factor));
    // If gas price is zero, assume max used gas.
    let limit = u128::from(max_used_gas);
    let approximate = scaled_fee
        .checked_div(u128::from(gas_price))
        .unwrap_or(limit);
    u64::try_from(min(approximate, limit)).expect("bounded by max_used_gas")
}

#[cfg(test)]
mod fee_tests {
    use super::*;

    #[test]
    fn mixed_mints_are_valued_at_their_block_prices() {
        let mint = |asset: u8, amount, price| {
            Transaction::mint(
                Default::default(),
                Default::default(),
                Default::default(),
                amount,
                [asset; 32].into(),
                price,
            )
            .into()
        };
        let mut block = Block::default();
        *block.transactions_mut() = vec![
            mint(1, 11, 5), // 11 * 2 / 5 rounds down to 4
            mint(2, 23, 0), // unpriced tip has zero reporting value
            mint(0, 17, 2),
        ];
        assert_eq!(mint_values(&block).unwrap(), (21, 2));
        *block.transactions_mut() = vec![mint(1, 23, 0), mint(0, 17, 0)];
        assert_eq!(mint_values(&block).unwrap(), (17, 0));
        *block.transactions_mut() = vec![mint(1, u64::MAX, 1), mint(0, 1, u64::MAX)];
        assert_eq!(mint_values(&block).unwrap(), (u64::MAX, u64::MAX));
        assert!(matches!(
            get_block_info(&block, 1_000_000_000, 100).unwrap(),
            BlockInfo::Block {
                gas_used: 100,
                block_fees: u64::MAX,
                ..
            }
        ));
    }
}
