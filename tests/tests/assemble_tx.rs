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
    config.utxo_validation = true;
    config.txpool.utxo_validation = true;
    config.gas_price_config.starting_exec_gas_price = starting_price;
    config.gas_price_config.min_exec_gas_price = starting_price;
    config
        .block_producer
        .fee_asset_rates
        .insert(fuel, 5.try_into().unwrap());
    let node = FuelService::new_node(config).await.unwrap();
    let client = FuelClient::from(node.bound_address);
    let graphql = async |query: String| {
        let response: serde_json::Value = reqwest::Client::new()
            .post(format!("http://{}/v1/graphql", node.bound_address))
            .json(&serde_json::json!({ "query": query }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(response.get("errors").is_none(), "{response}");
        response["data"].clone()
    };
    let data = graphql(r#"{ feeAssetQuotes { gasPrice rate } estimateGasPrice(blockHorizon: "1") { gasPrice } }"#.into()).await;
    let quote = &data["feeAssetQuotes"][0];
    assert_eq!(quote["rate"], "5");
    let base_price: u64 = data["estimateGasPrice"]["gasPrice"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(quote["gasPrice"], (5 * base_price).to_string());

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
