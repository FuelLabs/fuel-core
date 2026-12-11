use fuel_core::{
    chain_config::{
        ChainConfig,
        ContractConfig,
        MessageConfig,
        StateConfig,
        TESTNET_WALLET_SECRETS,
    },
    service::{
        Config,
        FuelService,
    },
};
use fuel_core_client::client::{
    FuelClient,
    types::{
        CoinType,
        TransactionStatus,
        assemble_tx::{
            Account,
            ChangePolicy,
            RequiredBalance,
        },
        primitives::{
            Bytes32,
            ContractId,
        },
    },
};
use fuel_core_types::{
    blockchain::transaction::TransactionExt,
    fuel_asm::{
        GTFArgs,
        Instruction,
        RegId,
        op,
    },
    fuel_crypto::SecretKey,
    fuel_tx::{
        Address,
        AssetId,
        Input,
        Output,
        Transaction,
        TransactionBuilder,
        TxPointer,
        Word,
        field::{
            Inputs,
            MaxFeeLimit,
        },
        policies::Policies,
    },
    fuel_types::{
        Nonce,
        canonical::Serialize,
    },
    fuel_vm::consts::WORD_SIZE,
    services::executor::TransactionExecutionResult,
};
use test_helpers::{
    assemble_tx::{
        AssembleAndRunTx,
        SigningAccount,
    },
    config_with_fee,
    default_signing_secret,
    default_signing_wallet,
};

#[test_case::test_case(AssetId::BASE, &[0, 1], 0, 0, 2; "two owners cover the ETH cap")]
#[test_case::test_case(AssetId::BASE, &[1], 900_000, 0, 2; "keep legacy ETH selection with a requested balance")]
#[test_case::test_case(AssetId::BASE, &[0, 1], 0, 1_000_000, 3; "fixed output consumes part of the combined balance")]
#[test_case::test_case(AssetId::new([42; 32]), &[0], 0, 0, 2; "select another FUEL coin for the cap")]
#[test_case::test_case(AssetId::new([42; 32]), &[1], 900_000, 0, 3; "leave requested FUEL available after the cap")]
#[tokio::test]
async fn assemble_transaction__funds_max_fee(
    asset: AssetId,
    prefilled_owners: &[u16],
    requested_amount: u64,
    output_amount: u64,
    expected_inputs: usize,
) {
    let max_fee = 1_500_000;
    let mut state = StateConfig::local_testnet();
    state.coins.truncate(expected_inputs);
    let owners: [Address; 2] = [
        state.coins[0].owner.clone().into(),
        state.coins[1].owner.clone().into(),
    ];
    let payer = owners[0];
    let mut inputs = Vec::new();
    for (index, coin) in state.coins.iter_mut().enumerate() {
        let witness = prefilled_owners.get(index).copied();
        let owner = owners[usize::from(witness.unwrap_or(0))];
        coin.owner = owner.into();
        coin.asset_id = asset;
        coin.amount = 1_000_000;
        if let Some(witness) = witness {
            inputs.push(Input::coin_signed(
                coin.utxo_id(),
                owner,
                coin.amount,
                coin.asset_id,
                coin.tx_pointer(),
                witness,
            ));
        }
    }
    let mut policies = Policies::new().with_max_fee(max_fee);
    let mut config = Config::local_node_with_state_config(state);
    if asset != AssetId::BASE {
        config.block_producer.enable_fee_assets = true;
        policies = policies.with_fee_asset(0);
        config
            .block_producer
            .fee_asset_rates
            .insert(asset, 5.try_into().unwrap());
    }
    let tx = Transaction::script(
        0,
        vec![],
        vec![],
        policies,
        inputs,
        vec![
            Output::change(payer, 0, asset),
            Output::coin(payer, output_amount, asset),
        ],
        vec![],
    );

    config.utxo_validation = true;
    config.gas_price_config.starting_exec_gas_price = 1000;
    config.gas_price_config.min_exec_gas_price = 1000;
    let node = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(node.bound_address);
    if asset != AssetId::BASE {
        client.produce_blocks(1, None).await.unwrap();
        node.await_gas_price_synced().await.unwrap();
    }
    let required_balances = vec![RequiredBalance {
        asset_id: asset,
        amount: requested_amount,
        account: Account::Address(payer),
        change_policy: ChangePolicy::Change(payer),
    }];

    let result = client
        .assemble_tx(&tx.into(), 1, required_balances, 0, None, false, None)
        .await
        .unwrap();

    let script = result.transaction.as_script().unwrap();
    assert_eq!(script.inputs().len(), expected_inputs);
    assert_eq!(script.max_fee_limit(), max_fee);
    assert!(matches!(
        result.status,
        TransactionExecutionResult::Success { total_fee, .. } if total_fee > 0
    ));
}

#[tokio::test]
async fn fee_assets_default_to_legacy_blocks_even_with_a_configured_rate() {
    use fuel_core_storage::transactional::AtomicView;
    use fuel_core_types::fuel_tx::{
        UniqueIdentifier,
        field::MintAssetId,
    };

    let chain = ChainConfig::local_testnet();
    let chain_id = chain.consensus_parameters.chain_id();
    let base = *chain.consensus_parameters.base_asset_id();
    let fuel = AssetId::from([42; 32]);
    let mut state = StateConfig::local_testnet();
    state.coins[1].asset_id = fuel;
    let sign = |i: usize, explicit_fee: bool| {
        let coin = &state.coins[i];
        let mut tx = TransactionBuilder::script(vec![], vec![]);
        tx.with_chain_id(chain_id)
            .add_unsigned_coin_input(
                TESTNET_WALLET_SECRETS[i].parse().unwrap(),
                coin.utxo_id(),
                coin.amount,
                coin.asset_id,
                coin.tx_pointer(),
            )
            .add_output(Output::change(coin.owner.clone().into(), 0, coin.asset_id))
            .max_fee_limit(1_000_000);
        if explicit_fee {
            tx.fee_asset(0);
        }
        tx.finalize_as_transaction()
    };
    let legacy = sign(0, false);
    let explicit = [sign(0, true), sign(1, true)];

    let mut config = Config::local_node_with_configs(chain, state);
    config.utxo_validation = true;
    config.txpool.utxo_validation = true;
    config.gas_price_config.min_exec_gas_price = 1000;
    config.gas_price_config.starting_exec_gas_price = 1000;
    config
        .block_producer
        .fee_asset_rates
        .insert(fuel, 5.try_into().unwrap());
    let node = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(node.bound_address);
    let empty = client.produce_blocks(1, None).await.unwrap();
    assert!(client.fee_asset_quotes(1).await.unwrap().is_empty());

    for tx in &explicit {
        for err in [
            client
                .assemble_transaction(tx, default_signing_wallet(), vec![])
                .await
                .unwrap_err(),
            client.dry_run(std::slice::from_ref(tx)).await.unwrap_err(),
            client.submit_and_await_commit(tx).await.unwrap_err(),
        ] {
            assert!(err.to_string().contains("FeeAsset policy"), "{err}");
        }
    }

    let TransactionStatus::Success { block_height, .. } =
        client.submit_and_await_commit(&legacy).await.unwrap()
    else {
        panic!("expected an ordinary ETH payment to commit");
    };
    let view = node.shared.database.on_chain().latest_view().unwrap();
    let block_at = |height| {
        view.get_sealed_block_by_height(&height)
            .unwrap()
            .unwrap()
            .entity
    };
    assert!(
        matches!(block_at(empty).transactions(), [Transaction::Mint(mint)] if mint.mint_asset_id() == &base)
    );
    assert!(
        matches!(block_at(block_height.into()).transactions(), [tx, Transaction::Mint(mint)] if tx.id(&chain_id) == legacy.id(&chain_id) && mint.mint_asset_id() == &base)
    );
}

#[test_case::test_case(1000, 0, op::ret(1), "SuccessStatus"; "paid")]
#[test_case::test_case(0, 0, op::ret(1), "SuccessStatus"; "free")]
#[test_case::test_case(0, 7, op::rvrt(1), "FailureStatus"; "tip_on_revert")]
#[tokio::test]
async fn assemble_and_submit_with_only_fee_asset_coins(
    starting_price: u64,
    tip: u64,
    instruction: Instruction,
    expected_status: &str,
) {
    let fuel = AssetId::from([42; 32]);
    let wallet = default_signing_wallet();
    let owner = wallet.owner();
    let mut state = StateConfig::local_testnet();
    state.coins.truncate(1);
    state.coins[0].owner = owner.into();
    state.coins[0].asset_id = fuel;
    let starting_balance = state.coins[0].amount;
    let mut config = Config::local_node_with_state_config(state);
    config.block_producer.enable_fee_assets = true;
    config.utxo_validation = true;
    config.txpool.utxo_validation = true;
    config.gas_price_config.starting_exec_gas_price = starting_price.max(1);
    if starting_price == 0 {
        config.gas_price_config.exec_gas_price_change_percent = 100;
    }
    config.gas_price_config.min_exec_gas_price = starting_price;
    config
        .block_producer
        .fee_asset_rates
        .insert(fuel, 5.try_into().unwrap());
    let node = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(node.bound_address);
    let announcement = client.produce_blocks(1, None).await.unwrap();
    node.await_gas_price_synced().await.unwrap();
    let graphql = async |query: String| {
        let response: serde_json::Value = reqwest::Client::new()
            .post(format!("http://{}/v1/graphql", node.bound_address))
            .json(&serde_json::json!({ "query": query, "extensions": { "required_fuel_block_height": u32::from(announcement) } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(response.get("errors").is_none(), "{response}");
        response["data"].clone()
    };
    let quote = client.fee_asset_quotes(1).await.unwrap().pop().unwrap();
    let base_price = client.estimate_gas_price(1).await.unwrap().gas_price.0;
    assert_eq!(quote.rate_numerator.0, 5 * quote.rate_denominator.0);
    assert_eq!(quote.announcement_height.0, u32::from(announcement));
    assert_eq!(quote.gas_price.0, 5 * base_price);

    let script = TransactionBuilder::script(instruction.to_bytes().to_vec(), vec![])
        .tip(tip)
        .fee_asset(0)
        .add_output(Output::change(owner, 0, fuel))
        .finalize_as_transaction();
    let tx = client
        .assemble_transaction(&script, wallet, vec![])
        .await
        .unwrap();
    let id = client.submit(&tx).await.unwrap();
    client.await_transaction_commit(&id).await.unwrap();
    let paid =
        u128::from(starting_balance) - client.balance(&owner, Some(&fuel)).await.unwrap();
    if starting_price == 0 {
        assert_eq!(paid, u128::from(tip));
    } else {
        assert!(paid > u128::from(tip));
    }
    let data = graphql(format!(
        r#"{{ transaction(id: "{id:#x}") {{ status {{
            __typename
            ... on {expected_status} {{ feeAssetId totalFee }}
        }} }} }}"#
    ))
    .await;
    let finalized = &data["transaction"]["status"];
    assert_eq!(finalized["__typename"], expected_status);
    assert_eq!(finalized["feeAssetId"], format!("{fuel:#x}"));
    assert_eq!(finalized["totalFee"], paid.to_string());
}

#[test_case::test_case(true; "quotes while following")]
#[test_case::test_case(false; "imports with fee assets disabled")]
#[tokio::test]
async fn fee_asset_quote_from_live_feed_persists_on_a_follower(follower_enabled: bool) {
    use fuel_core::service::{
        config::Trigger,
        fee_assets::feed,
    };
    use fuel_core_types::{
        signer::SignMode,
        tai64::Tai64,
    };
    use std::time::Duration;

    let fuel = AssetId::new([42; 32]);
    let contract = ContractId::new([17; 32]);
    let now: u64 = Tai64::now().to_unix().try_into().unwrap();
    let mut response = Vec::from(2u64.to_be_bytes());
    for (bid, ask) in [(8u128, 10u128), (3, 4)] {
        response.extend(1u64.to_be_bytes());
        response.extend(bid.to_be_bytes());
        response.extend(ask.to_be_bytes());
        response.push(9);
        response.extend(now.to_be_bytes());
    }
    let mut code: Vec<u8> = [
        op::addi(0x10, RegId::IS, 12),
        op::movi(0x11, response.len() as u32),
        op::retd(0x10, 0x11),
    ]
    .into_iter()
    .collect();
    code.extend(response);
    code.resize(code.len().next_multiple_of(4), 0);
    let mut state = StateConfig::local_testnet();
    state.contracts.push(ContractConfig {
        contract_id: contract,
        code,
        ..Default::default()
    });
    let mut config = Config::local_node_with_state_config(state);
    config.block_producer.enable_fee_assets = true;
    config.gas_price_config.starting_exec_gas_price = 3;
    config.gas_price_config.min_exec_gas_price = 3;
    config.gas_price_config.exec_gas_price_change_percent = 0;
    config.fee_asset_feed = Some(feed::Config {
        contract_id: contract,
        base: feed::Asset {
            feed_asset_id: AssetId::new([1; 32]),
            decimals: 9,
        },
        assets: [(
            fuel,
            feed::Asset {
                feed_asset_id: AssetId::new([2; 32]),
                decimals: 9,
            },
        )]
        .into(),
        margin_bps: 2500,
        threshold_bps: 500,
        max_age_secs: 300,
    });
    let node = FuelService::new_node(config.clone()).await.unwrap();
    let client = FuelClient::from(node.bound_address);
    assert!(client.fee_asset_quotes(1).await.unwrap().is_empty());
    // ceil(3 * ask(base) / bid(fee) * 1.25) = 13, with no paying transaction.
    let (height, published) = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let height = client
                .produce_blocks(1, Some(Tai64::now().0))
                .await
                .unwrap();
            let rows = client.fee_asset_quotes(1).await.unwrap();
            if let Some(quote) = rows.first() {
                break (height, quote.clone());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(published.rate_numerator.0, 13);
    assert_eq!(published.rate_denominator.0, 3);
    assert_eq!(published.announcement_height.0, u32::from(height));
    let next = client.produce_blocks(1, None).await.unwrap();
    assert_eq!(
        client.fee_asset_quotes(1).await.unwrap()[0]
            .announcement_height
            .0,
        u32::from(height)
    );

    use fuel_core_storage::transactional::AtomicView;
    config.block_production = Trigger::Never;
    config.consensus_signer = SignMode::Unavailable;
    config.fee_asset_feed = None;
    config.block_producer.enable_fee_assets = follower_enabled;
    let directory = tempfile::tempdir().unwrap();
    config.combined_db_config.database_path = directory.path().to_owned();
    let follower = FuelService::new_node(config.clone()).await.unwrap();
    let view = node.shared.database.on_chain().latest_view().unwrap();
    for h in 1..=u32::from(next) {
        let block = view.get_sealed_block_by_height(&h.into()).unwrap().unwrap();
        follower
            .shared
            .block_importer
            .execute_and_commit(block)
            .await
            .unwrap();
    }
    let mut rpc = FuelClient::from(follower.bound_address);
    rpc.with_required_fuel_block_height(Some(next));
    let quotes = rpc.fee_asset_quotes(1).await.unwrap();
    if follower_enabled {
        assert_eq!(quotes[0].rate_numerator.0, 13);
    } else {
        assert!(quotes.is_empty());
    }
    follower
        .send_stop_signal_and_await_shutdown()
        .await
        .unwrap();
    drop(follower);
    config.block_producer.enable_fee_assets = true;
    let follower = FuelService::new_node(config).await.unwrap();
    let mut client = FuelClient::from(follower.bound_address);
    client.with_required_fuel_block_height(Some(next));
    let recovered = client.fee_asset_quotes(1).await.unwrap().pop().unwrap();
    assert_eq!(AssetId::from(recovered.asset_id), fuel);
    assert_eq!(recovered.gas_price.0, published.gas_price.0);
    assert_eq!(
        recovered.announcement_height.0,
        published.announcement_height.0
    );
}

#[tokio::test]
async fn assemble_transaction__witness_limit() {
    let config = config_with_fee();
    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);

    // Given
    let tx = TransactionBuilder::script(vec![op::ret(1)].into_iter().collect(), vec![])
        .witness_limit(10000)
        .finalize_as_transaction();

    // When
    let tx = client
        .assemble_transaction(&tx, default_signing_wallet(), vec![])
        .await
        .unwrap();
    let status = client.dry_run(&vec![tx]).await.unwrap();

    // Then
    let status = status.into_iter().next().unwrap();
    assert!(matches!(
        status.result,
        TransactionExecutionResult::Success { .. }
    ));
}

#[tokio::test]
async fn assemble_transaction__preserves_users_variable_output_even_if_it_is_empty() {
    let config = config_with_fee();
    let base_asset_id = config.base_asset_id();
    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);
    let secret: SecretKey = TESTNET_WALLET_SECRETS[1].parse().unwrap();
    let account = SigningAccount::Wallet(secret);
    let CoinType::Coin(coin) = client
        .coins_to_spend(&account.owner(), vec![(base_asset_id, 100, None)], None)
        .await
        .unwrap()[0][0]
    else {
        panic!("Expected a coin");
    };

    // Given
    let tx: Transaction =
        TransactionBuilder::script(vec![op::ret(1)].into_iter().collect(), vec![])
            .add_unsigned_coin_input(
                secret,
                coin.utxo_id,
                coin.amount,
                coin.asset_id,
                TxPointer::new(coin.block_created.into(), coin.tx_created_idx),
            )
            .add_output(Output::change(account.owner(), 0, base_asset_id))
            .add_output(Output::variable(Default::default(), 0, Default::default()))
            .finalize_as_transaction();

    // When
    let tx = client
        .assemble_transaction(&tx, default_signing_wallet(), vec![])
        .await
        .unwrap();
    let status = client.dry_run(&vec![tx.clone()]).await.unwrap();
    let status = status.into_iter().next().unwrap();
    assert!(matches!(
        status.result,
        TransactionExecutionResult::Success { .. }
    ));

    // Then
    let outputs = tx.outputs();
    assert_eq!(outputs.len(), 2);
    assert!(outputs[0].is_change());
    assert!(outputs[1].is_variable());
}

#[tokio::test]
async fn assemble_transaction__input_without_witness() {
    let config = config_with_fee();
    let base_asset_id = config.base_asset_id();
    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);
    let account = default_signing_wallet();
    let CoinType::Coin(coin) = client
        .coins_to_spend(&account.owner(), vec![(base_asset_id, 100, None)], None)
        .await
        .unwrap()[0][0]
    else {
        panic!("Expected a coin");
    };

    // Given
    let tx = Transaction::script(
        0,
        vec![],
        vec![],
        Policies::new(),
        vec![Input::coin_signed(
            coin.utxo_id,
            coin.owner,
            coin.amount,
            coin.asset_id,
            TxPointer::new(coin.block_created.into(), coin.tx_created_idx),
            0,
        )],
        vec![],
        vec![],
    );

    // When
    let tx = client
        .assemble_transaction(&tx.into(), account, vec![])
        .await
        .unwrap();
    let status = client.dry_run(&vec![tx]).await.unwrap();

    // Then
    let status = status.into_iter().next().unwrap();
    assert!(matches!(
        status.result,
        TransactionExecutionResult::Success { .. }
    ));
}

#[tokio::test]
async fn assemble_transaction__user_provided_change_output() {
    let config = config_with_fee();
    let base_asset_id = config.base_asset_id();
    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);
    let account = default_signing_wallet();
    let CoinType::Coin(coin) = client
        .coins_to_spend(&account.owner(), vec![(base_asset_id, 100, None)], None)
        .await
        .unwrap()[0][0]
    else {
        panic!("Expected a coin");
    };

    // Given
    let tx = Transaction::script(
        0,
        vec![],
        vec![],
        Policies::new(),
        vec![Input::coin_signed(
            coin.utxo_id,
            coin.owner,
            coin.amount,
            coin.asset_id,
            TxPointer::new(coin.block_created.into(), coin.tx_created_idx),
            0,
        )],
        vec![Output::Change {
            asset_id: base_asset_id,
            to: coin.owner,
            amount: 0,
        }],
        vec![],
    );

    // When
    let tx = client
        .assemble_transaction(
            &tx.into(),
            account.clone(),
            vec![RequiredBalance {
                asset_id: base_asset_id,
                amount: 0,
                account: account.clone().into_account(),
                change_policy: ChangePolicy::Change(account.owner()),
            }],
        )
        .await
        .unwrap();
    let status = client.dry_run(&vec![tx]).await.unwrap();

    // Then
    let status = status.into_iter().next().unwrap();
    assert!(matches!(
        status.result,
        TransactionExecutionResult::Success { .. }
    ));
}

#[tokio::test]
async fn assemble_transaction__finds_another_input_if_inputs_not_spendable() {
    // Given
    let data = [5; 99].to_vec();

    let mut state_config = StateConfig::default();
    let secret = default_signing_secret();
    let recipient = Address::from(*secret.public_key().hash());
    let account = SigningAccount::Wallet(secret);
    let nonce: Nonce = [1; 32].into();
    let amount = Word::MAX / 2;
    let sender = Address::default();
    let message = MessageConfig {
        sender,
        recipient,
        nonce,
        amount,
        data: data.clone(),
        ..Default::default()
    };
    let second_message = MessageConfig {
        sender,
        recipient,
        nonce: [2; 32].into(),
        amount: Word::MAX / 2,
        data: vec![],
        ..Default::default()
    };
    state_config.messages.push(message.clone());
    state_config.messages.push(second_message.clone());
    let mut config = Config::local_node_with_state_config(state_config);
    config.utxo_validation = true;
    config.txpool.utxo_validation = true;
    config.gas_price_config.min_exec_gas_price = 1000;

    let base_asset_id = config.base_asset_id();
    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);

    let tx = Transaction::script(
        0,
        vec![],
        vec![],
        Policies::new(),
        vec![Input::message_data_signed(
            message.sender,
            message.recipient,
            message.amount,
            message.nonce,
            0,
            message.data,
        )],
        vec![Output::Change {
            asset_id: base_asset_id,
            to: account.owner(),
            amount: 0,
        }],
        vec![],
    );

    // When
    let res = client
        .assemble_transaction(&tx.into(), account.clone(), vec![])
        .await;

    // then
    let tx = res.unwrap();
    let status = client.submit_and_await_commit(&tx).await.unwrap();
    assert!(matches!(status, TransactionStatus::Success { .. }));
}

#[tokio::test]
async fn assemble_transaction__transfer_non_based_asset() {
    let mut state_config = StateConfig::local_testnet();
    let chain_config = ChainConfig::local_testnet();

    let secret: SecretKey = TESTNET_WALLET_SECRETS[1].parse().unwrap();
    let account = SigningAccount::Wallet(secret);
    let owner = account.owner();
    let base_asset_id = *chain_config.consensus_parameters.base_asset_id();
    let non_base_asset_id = AssetId::from([1; 32]);
    assert_ne!(base_asset_id, non_base_asset_id);

    // Given
    state_config.coins[0].owner = owner.into();
    state_config.coins[0].asset_id = base_asset_id;
    state_config.coins[1].owner = owner.into();
    state_config.coins[1].asset_id = non_base_asset_id;

    let mut config = Config::local_node_with_configs(chain_config, state_config);
    config.utxo_validation = true;
    config.gas_price_config.min_exec_gas_price = 1000;

    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);

    // Given
    let recipient = Address::new([123; 32]);
    let amount = 5_000;
    let tx = TransactionBuilder::script(vec![op::ret(1)].into_iter().collect(), vec![])
        .add_output(Output::Coin {
            to: recipient,
            asset_id: non_base_asset_id,
            amount,
        })
        .finalize_as_transaction();

    // When
    let tx = client
        .assemble_transaction(
            &tx,
            default_signing_wallet(),
            vec![RequiredBalance {
                asset_id: non_base_asset_id,
                amount,
                account: account.clone().into_account(),
                change_policy: ChangePolicy::Change(owner),
            }],
        )
        .await
        .unwrap();
    let status = client.dry_run(&vec![tx.clone()]).await.unwrap();

    // Then
    let status = status.into_iter().next().unwrap();
    assert!(matches!(
        status.result,
        TransactionExecutionResult::Success { .. }
    ));
}

#[tokio::test]
async fn assemble_transaction__adds_change_output_for_non_required_non_base_balance() {
    let mut state_config = StateConfig::local_testnet();
    let chain_config = ChainConfig::local_testnet();

    let secret: SecretKey = TESTNET_WALLET_SECRETS[1].parse().unwrap();
    let account = SigningAccount::Wallet(secret);
    let owner = account.owner();
    let base_asset_id = *chain_config.consensus_parameters.base_asset_id();
    let non_base_asset_id = AssetId::from([1; 32]);
    assert_ne!(base_asset_id, non_base_asset_id);

    // Given
    state_config.coins[0].owner = owner.into();
    state_config.coins[0].asset_id = base_asset_id;
    state_config.coins[1].owner = owner.into();
    state_config.coins[1].asset_id = non_base_asset_id;

    let mut config = Config::local_node_with_configs(chain_config, state_config);
    config.utxo_validation = true;
    config.gas_price_config.min_exec_gas_price = 1000;

    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);
    let CoinType::Coin(coin) = client
        .coins_to_spend(&owner, vec![(non_base_asset_id, 100, None)], None)
        .await
        .unwrap()[0][0]
    else {
        panic!("Expected a coin");
    };

    // Given
    let tx = TransactionBuilder::script(vec![op::ret(1)].into_iter().collect(), vec![])
        .add_unsigned_coin_input(
            secret,
            coin.utxo_id,
            coin.amount,
            coin.asset_id,
            TxPointer::new(coin.block_created.into(), coin.tx_created_idx),
        )
        .finalize_as_transaction();

    // When
    let tx = client
        .assemble_transaction(&tx, default_signing_wallet(), vec![])
        .await
        .unwrap();
    let status = client.dry_run(&vec![tx.clone()]).await.unwrap();
    let status = status.into_iter().next().unwrap();
    assert!(matches!(
        status.result,
        TransactionExecutionResult::Success { .. }
    ));

    // Then
    let outputs = tx.outputs();
    assert_eq!(outputs.len(), 2);
    assert!(outputs[0].is_change());
    assert_eq!(outputs[0].asset_id(), Some(&non_base_asset_id));
    assert!(outputs[1].is_change());
    assert_eq!(outputs[1].asset_id(), Some(&base_asset_id));
}

const NUMBER_OF_CONTRACT: usize = 250;
const CALL_SIZE: usize = ContractId::LEN + WORD_SIZE * 2;

#[tokio::test]
async fn assemble_transaction__adds_automatically_250_contracts() {
    let mut state_config = StateConfig::local_testnet();
    let chain_config = ChainConfig::local_testnet();
    const CONTRACT_ID_REGISTER: RegId = RegId::new(0x10);
    const OFFSET_REGISTER: RegId = RegId::new(0x11);

    // Given
    let mut script = vec![];
    let mut script_data = vec![];

    for i in 0..NUMBER_OF_CONTRACT {
        let contract_id = ContractId::new([(i + 1) as u8; 32]);
        let config = ContractConfig {
            contract_id,
            code: vec![op::ret(1)].into_iter().collect(),
            tx_id: Bytes32::new([i as u8; 32]),
            output_index: Default::default(),
            tx_pointer_block_height: Default::default(),
            tx_pointer_tx_idx: Default::default(),
            states: Default::default(),
            balances: Default::default(),
        };
        state_config.contracts.push(config);

        let call_ith_contract = vec![
            op::movi(OFFSET_REGISTER, CALL_SIZE.try_into().unwrap()),
            op::muli(OFFSET_REGISTER, OFFSET_REGISTER, i.try_into().unwrap()),
            // Get pointer to the start of script data
            op::gtf_args(CONTRACT_ID_REGISTER, 0x00, GTFArgs::ScriptData),
            // Shift pointer to i'th contract in the script data.
            op::add(CONTRACT_ID_REGISTER, CONTRACT_ID_REGISTER, OFFSET_REGISTER),
            op::call(CONTRACT_ID_REGISTER, RegId::ZERO, 0x11, RegId::CGAS),
        ];
        let script_data_to_call_ith_contract = contract_id
            .to_bytes()
            .into_iter()
            .chain(Word::MIN.to_be_bytes())
            .chain(Word::MIN.to_be_bytes());

        script.extend(call_ith_contract);
        script_data.extend(script_data_to_call_ith_contract);
    }
    // Return success at the end of the script
    script.push(op::ret(1));

    let mut config = Config::local_node_with_configs(chain_config, state_config);
    config.utxo_validation = true;
    config.gas_price_config.min_exec_gas_price = 1000;

    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);

    // When
    let status = client
        .run_script(
            script.into_iter().collect(),
            script_data,
            default_signing_wallet(),
        )
        .await
        .unwrap();

    // Then
    assert!(
        matches!(status, TransactionStatus::Success { .. }),
        "{:?}",
        status
    );
}

#[tokio::test]
async fn assemble_transaction__adds_automatically_contracts__the_same_contract_twice() {
    let mut state_config = StateConfig::local_testnet();
    let chain_config = ChainConfig::local_testnet();
    const CONTRACT_ID_REGISTER: RegId = RegId::new(0x10);

    // Given
    let contract_id = ContractId::new([1; 32]);
    let config = ContractConfig {
        contract_id,
        code: vec![op::ret(1)].into_iter().collect(),
        tx_id: Bytes32::new([123; 32]),
        output_index: Default::default(),
        tx_pointer_block_height: Default::default(),
        tx_pointer_tx_idx: Default::default(),
        states: Default::default(),
        balances: Default::default(),
    };
    state_config.contracts.push(config);

    let mut script = vec![];
    let mut script_data = vec![];

    for _ in 0..2 {
        let call_ith_contract = vec![
            // Get pointer to the start of script data
            op::gtf_args(CONTRACT_ID_REGISTER, 0x00, GTFArgs::ScriptData),
            op::call(CONTRACT_ID_REGISTER, RegId::ZERO, 0x11, RegId::CGAS),
        ];
        let script_data_to_call_ith_contract = contract_id
            .to_bytes()
            .into_iter()
            .chain(Word::MIN.to_be_bytes())
            .chain(Word::MIN.to_be_bytes());

        script.extend(call_ith_contract);
        script_data.extend(script_data_to_call_ith_contract);
    }
    // Return success at the end of the script
    script.push(op::ret(1));

    let mut config = Config::local_node_with_configs(chain_config, state_config);
    config.utxo_validation = true;
    config.gas_price_config.min_exec_gas_price = 1000;

    let service = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(service.bound_address);

    // When
    let status = client
        .run_script(
            script.into_iter().collect(),
            script_data,
            default_signing_wallet(),
        )
        .await
        .unwrap();

    // Then
    assert!(
        matches!(status, TransactionStatus::Success { .. }),
        "{:?}",
        status
    );
}
